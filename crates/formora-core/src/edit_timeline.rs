//! Non-linear video editing timeline, imported media metadata, clips, and transitions.
//! See `docs/video-editing.md`.
use crate::error::{Code, Error, quoted};
use crate::operation;
use crate::project::AssetId;
use crate::scene::{Scene, SceneError, fail, valid_id};
use crate::sequence::validate_rate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const DEFAULT_EDIT_FPS_NUM: u64 = 24;
pub const DEFAULT_EDIT_FPS_DEN: u64 = 1;
pub const DEFAULT_EDIT_WIDTH: u32 = 640;
pub const DEFAULT_EDIT_HEIGHT: u32 = 360;
pub const DEFAULT_EDIT_SAMPLE_RATE: u32 = 48_000;

pub const MAX_EDIT_FRAMES: u64 = 1_000_000;
pub const MAX_EDIT_SIDE: u32 = 8192;
pub const MAX_EDIT_SAMPLE_RATE: u32 = 384_000;
pub const MIN_CLIP_SPEED: f64 = 0.1;
pub const MAX_CLIP_SPEED: f64 = 10.0;
pub const MIN_CLIP_GAIN_DB: f64 = -96.0;
pub const MAX_CLIP_GAIN_DB: f64 = 24.0;
pub const MIN_CLIP_PAN: f64 = -1.0;
pub const MAX_CLIP_PAN: f64 = 1.0;
pub const MAX_MEDIA_CLIPS: usize = 1_024;
pub const MAX_EDITS: usize = 256;
pub const MAX_CLIPS_PER_EDIT: usize = 4_096;
pub const MAX_TRANSITIONS_PER_EDIT: usize = 2_048;

fn default_speed() -> f64 {
    1.0
}

/// Kind of imported media clip stored in `scene.media_clips`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Avi,
    FrameSequence,
}

/// Image format of an imported frame sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FrameSequenceFormat {
    Png,
    Exr,
}

/// Imported AVI or ordered PNG/EXR frame-sequence asset metadata stored in `project.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MediaAssetDoc {
    pub kind: MediaKind,
    /// Content-addressed SHA-256 asset IDs (1 entry for `avi`, ordered frames for `frame_sequence`).
    pub assets: Vec<String>,
    /// Frame image format when `kind` is `frame_sequence`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_format: Option<FrameSequenceFormat>,
    /// Frame width in pixels (`1..=8192`).
    pub width: u32,
    /// Frame height in pixels (`1..=8192`).
    pub height: u32,
    /// Total frame count (`>= 1`).
    pub frames: u64,
    /// Optional rational frame rate numerator (set for `avi`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps_num: Option<u64>,
    /// Optional rational frame rate denominator (set for `avi`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps_den: Option<u64>,
    /// True when the AVI contains an embedded PCM audio stream.
    #[serde(default)]
    pub has_audio: bool,
    /// Embedded audio sample rate in Hz (when `has_audio` is true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_sample_rate: Option<u32>,
    /// Embedded audio channel count (when `has_audio` is true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_channels: Option<u16>,
    /// Embedded audio sample frame count (when `has_audio` is true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_frames: Option<u64>,
    /// Total stored size in bytes across all referenced assets.
    pub size_bytes: u64,
}

/// Logical kind of an edit track inferred from its name prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TrackKind {
    Video,
    Audio,
}

/// Determines whether a track name is a video (`v*`) or audio (`a*`) track.
pub fn parse_track_kind(track: &str) -> Option<TrackKind> {
    match track.as_bytes().first().copied() {
        Some(b'v' | b'V') => Some(TrackKind::Video),
        Some(b'a' | b'A') => Some(TrackKind::Audio),
        _ => None,
    }
}

/// Deterministic natural ordering key for track names (`v1` < `v2` < `v10`).
pub fn track_sort_key(track: &str) -> (&str, u64, &str) {
    let split = track
        .rfind(|c: char| !c.is_ascii_digit())
        .map_or(0, |i| i + 1);
    let prefix = &track[..split];
    let num = track[split..].parse::<u64>().unwrap_or(u64::MAX);
    (prefix, num, track)
}

/// Supported transition types between two clips on the same track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TransitionKind {
    Cross,
    Wipe,
    AudioCrossfade,
}

/// One placed video or audio clip inside an [`EditTimelineDoc`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditClipDoc {
    pub id: String,
    pub track: String,
    /// Media clip ID in `scene.media_clips` or sound ID in `scene.audio.sounds`.
    pub media: String,
    /// Zero-based timeline start frame.
    pub at: u64,
    /// Zero-based source start offset in timeline frames.
    pub source_start: u64,
    /// Clip duration on the timeline in frames (`1..=1_000_000`).
    pub frames: u64,
    /// Constant playback speed multiplier (`0.1..=10.0`, default `1.0`).
    #[serde(default = "default_speed")]
    pub speed: f64,
    /// Audio gain in decibels (`-96.0..=24.0`, default `0.0`).
    #[serde(default)]
    pub gain_db: f64,
    /// Unity-center equal-power stereo pan (`-1.0..=1.0`, default `0.0`).
    #[serde(default)]
    pub pan: f64,
    /// Linear fade-in length in timeline frames (default `0`).
    #[serde(default)]
    pub fade_in_frames: u64,
    /// Linear fade-out length in timeline frames (default `0`).
    #[serde(default)]
    pub fade_out_frames: u64,
}

impl EditClipDoc {
    /// Exclusive timeline end frame (`at + frames`).
    pub fn end(&self) -> u64 {
        self.at.saturating_add(self.frames)
    }
}

/// A transition connecting two clips on the same track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditTransitionDoc {
    pub id: String,
    pub from: String,
    pub to: String,
    pub kind: TransitionKind,
    /// Transition duration in frames (`>= 1`).
    pub frames: u64,
    /// Inclusive timeline start frame of the transition window.
    pub start_frame: u64,
    /// Exclusive timeline end frame of the transition window.
    pub end_frame: u64,
}

/// An edit timeline stored in `Scene::edits`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditTimelineDoc {
    pub fps_num: u64,
    pub fps_den: u64,
    pub width: u32,
    pub height: u32,
    pub sample_rate: u32,
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub clips: BTreeMap<String, EditClipDoc>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<EditTransitionDoc>,
}

impl EditTimelineDoc {
    /// Returns the total frame length of the timeline (max end frame across clips and transitions).
    pub fn total_frames(&self) -> u64 {
        let clip_end = self.clips.values().map(EditClipDoc::end).max().unwrap_or(0);
        let tr_end = self
            .transitions
            .iter()
            .map(|t| t.end_frame)
            .max()
            .unwrap_or(0);
        clip_end.max(tr_end)
    }

    /// Generates the next unused deterministic clip ID (`c1`, `c2`, ...).
    pub fn next_clip_id(&self) -> String {
        let mut n = 1u64;
        loop {
            let candidate = format!("c{n}");
            if !self.clips.contains_key(&candidate) {
                return candidate;
            }
            n = n.saturating_add(1);
        }
    }

    /// Generates the next unused deterministic transition ID (`t1`, `t2`, ...).
    pub fn next_transition_id(&self) -> String {
        let used: BTreeSet<&str> = self.transitions.iter().map(|t| t.id.as_str()).collect();
        let mut n = 1u64;
        loop {
            let candidate = format!("t{n}");
            if !used.contains(candidate.as_str()) {
                return candidate;
            }
            n = n.saturating_add(1);
        }
    }
}

/// Exact rational conversion from timeline frame index to integer sample frame index.
pub fn frame_to_sample(frame: u64, sample_rate: u32, fps_num: u64, fps_den: u64) -> u64 {
    if fps_num == 0 {
        return 0;
    }
    ((u128::from(frame) * u128::from(sample_rate) * u128::from(fps_den)) / u128::from(fps_num))
        as u64
}

/// Validates edit timeline resolution and sample rate.
pub fn validate_edit_settings(
    fps_num: u64,
    fps_den: u64,
    width: u32,
    height: u32,
    sample_rate: u32,
) -> operation::Result<()> {
    validate_rate(fps_num, fps_den, "/fps_num").map_err(|_| {
        Error::new(
            Code::EditInvalidParameter,
            "/fps_num",
            format!("invalid frame rate {fps_num}/{fps_den}"),
        )
        .hint("use fps_num >= 1, fps_den >= 1, and fps_num <= 1000 * fps_den")
    })?;
    if width == 0 || width > MAX_EDIT_SIDE {
        return Err(Error::new(
            Code::EditInvalidParameter,
            "/width",
            format!("width must be in 1..={MAX_EDIT_SIDE}, got {width}"),
        ));
    }
    if height == 0 || height > MAX_EDIT_SIDE {
        return Err(Error::new(
            Code::EditInvalidParameter,
            "/height",
            format!("height must be in 1..={MAX_EDIT_SIDE}, got {height}"),
        ));
    }
    if sample_rate == 0 || sample_rate > MAX_EDIT_SAMPLE_RATE {
        return Err(Error::new(
            Code::EditInvalidParameter,
            "/sample_rate",
            format!("sample_rate must be in 1..={MAX_EDIT_SAMPLE_RATE}, got {sample_rate}"),
        ));
    }
    Ok(())
}

/// Validates that a clip's timeline span `[at, at + frames)` does not overflow or exceed `MAX_EDIT_FRAMES`.
pub fn check_clip_timeline_bounds(at: u64, frames: u64) -> operation::Result<()> {
    let end = at.checked_add(frames).ok_or_else(|| {
        Error::new(
            Code::EditInvalidParameter,
            "/at",
            "clip timeline range overflows u64",
        )
    })?;
    if end > MAX_EDIT_FRAMES {
        return Err(Error::new(
            Code::EditInvalidParameter,
            "/at",
            format!("clip end frame {end} exceeds maximum timeline length {MAX_EDIT_FRAMES}"),
        )
        .hint("move the clip earlier or shorten its duration"));
    }
    Ok(())
}

/// Validates clip playback parameters (`speed`, `gain_db`, `pan`, `frames`).
pub fn validate_clip_params(
    frames: u64,
    speed: f64,
    gain_db: f64,
    pan: f64,
) -> operation::Result<()> {
    if frames == 0 || frames > MAX_EDIT_FRAMES {
        return Err(Error::new(
            Code::EditInvalidParameter,
            "/frames",
            format!("frames must be in 1..={MAX_EDIT_FRAMES}, got {frames}"),
        ));
    }
    if !speed.is_finite() || !(MIN_CLIP_SPEED..=MAX_CLIP_SPEED).contains(&speed) {
        return Err(Error::new(
            Code::EditInvalidParameter,
            "/speed",
            format!("speed must be finite and in {MIN_CLIP_SPEED}..={MAX_CLIP_SPEED}, got {speed}"),
        ));
    }
    if !gain_db.is_finite() || !(MIN_CLIP_GAIN_DB..=MAX_CLIP_GAIN_DB).contains(&gain_db) {
        return Err(Error::new(
            Code::EditInvalidParameter,
            "/gain_db",
            format!(
                "gain_db must be finite and in {MIN_CLIP_GAIN_DB}..={MAX_CLIP_GAIN_DB}, got {gain_db}"
            ),
        ));
    }
    if !pan.is_finite() || !(MIN_CLIP_PAN..=MAX_CLIP_PAN).contains(&pan) {
        return Err(Error::new(
            Code::EditInvalidParameter,
            "/pan",
            format!("pan must be finite and in {MIN_CLIP_PAN}..={MAX_CLIP_PAN}, got {pan}"),
        ));
    }
    Ok(())
}

/// Checks whether two clips on the same track have an unauthorized overlap.
/// Overlap is allowed only when linked by a transition whose `frames` matches the overlap length.
pub fn check_track_overlaps(
    edit: &EditTimelineDoc,
    candidate: &EditClipDoc,
) -> operation::Result<()> {
    let c_start = candidate.at;
    let c_end = candidate.at.checked_add(candidate.frames).ok_or_else(|| {
        Error::new(
            Code::EditInvalidParameter,
            "/frames",
            "clip timeline range overflows u64",
        )
    })?;
    for other in edit.clips.values() {
        if other.id == candidate.id || other.track != candidate.track {
            continue;
        }
        let o_start = other.at;
        let o_end = other.end();
        if c_start < o_end && o_start < c_end {
            let overlap = c_end.min(o_end) - c_start.max(o_start);
            let allowed = edit.transitions.iter().any(|t| {
                t.frames == overlap
                    && ((t.from == candidate.id && t.to == other.id)
                        || (t.from == other.id && t.to == candidate.id))
            });
            if !allowed {
                return Err(Error::new(
                    Code::EditOverlap,
                    "/at",
                    format!(
                        "clip {} ({c_start}..{c_end}) overlaps clip {} ({o_start}..{o_end}) on track {}",
                        quoted(&candidate.id),
                        quoted(&other.id),
                        quoted(&candidate.track)
                    ),
                )
                .hint("move/trim the clip or add an explicit transition"));
            }
        }
    }
    Ok(())
}

/// Validates a clip's source range against its referenced media or audio asset.
pub fn check_clip_source_range(
    scene: &Scene,
    edit: &EditTimelineDoc,
    track_kind: TrackKind,
    media_id: &str,
    source_start: u64,
    frames: u64,
    speed: f64,
) -> operation::Result<()> {
    match track_kind {
        TrackKind::Video => {
            let Some(media) = scene.media_clips.get(media_id) else {
                return Err(Error::new(
                    Code::MediaNotFound,
                    "/media",
                    format!("media clip {} does not exist", quoted(media_id)),
                )
                .hint("import it with media.import"));
            };
            let consumed = libm::ceil((frames as f64) * speed - 1e-9) as u64;
            let src_end = source_start.checked_add(consumed).ok_or_else(|| {
                Error::new(
                    Code::EditSourceOutOfRange,
                    "/source_start",
                    "clip source range overflows u64",
                )
            })?;
            if src_end > media.frames {
                return Err(Error::new(
                    Code::EditSourceOutOfRange,
                    "/frames",
                    format!(
                        "source range {source_start}..{src_end} exceeds media {} length ({} frames)",
                        quoted(media_id),
                        media.frames
                    ),
                )
                .hint("reduce frames, source_start, or speed"));
            }
            Ok(())
        }
        TrackKind::Audio => {
            let (src_frames, src_rate) = if let Some(sound) = scene.audio.sounds.get(media_id) {
                (sound.frames, sound.sample_rate)
            } else if let Some(media) = scene.media_clips.get(media_id) {
                if !media.has_audio {
                    return Err(Error::new(
                        Code::EditInvalidParameter,
                        "/media",
                        format!("media clip {} has no audio stream", quoted(media_id)),
                    ));
                }
                (
                    media.audio_frames.unwrap_or(0),
                    media.audio_sample_rate.unwrap_or(edit.sample_rate),
                )
            } else {
                return Err(Error::new(
                    Code::MediaNotFound,
                    "/media",
                    format!("audio/media asset {} does not exist", quoted(media_id)),
                )
                .hint("import WAV audio with audio.import or AVI video with media.import"));
            };
            if src_rate == 0 {
                return Err(Error::new(
                    Code::EditSourceOutOfRange,
                    "/media",
                    format!("audio asset {} has zero sample rate", quoted(media_id)),
                ));
            }
            let src_start_edit_samples =
                frame_to_sample(source_start, edit.sample_rate, edit.fps_num, edit.fps_den) as f64;
            let clip_edit_samples =
                frame_to_sample(frames, edit.sample_rate, edit.fps_num, edit.fps_den) as f64;
            let required_src_samples = (src_start_edit_samples + clip_edit_samples * speed)
                * (f64::from(src_rate) / f64::from(edit.sample_rate));
            if required_src_samples > (src_frames as f64) + 1e-3 {
                return Err(Error::new(
                    Code::EditSourceOutOfRange,
                    "/frames",
                    format!(
                        "audio source range ({required_src_samples:.1} samples) exceeds {} length ({src_frames} samples)",
                        quoted(media_id)
                    ),
                )
                .hint("reduce frames, source_start, or speed"));
            }
            Ok(())
        }
    }
}

pub(crate) fn validate_media_entry(
    id: &str,
    media: &MediaAssetDoc,
) -> std::result::Result<(), SceneError> {
    if !valid_id(id) {
        return fail(format!("invalid media clip ID: {id}"));
    }
    if media.width == 0
        || media.width > MAX_EDIT_SIDE
        || media.height == 0
        || media.height > MAX_EDIT_SIDE
        || media.frames == 0
        || media.assets.is_empty()
    {
        return fail(format!("invalid media clip metadata: {id}"));
    }
    for asset in &media.assets {
        if asset.parse::<AssetId>().is_err() {
            return fail(format!("invalid asset hash in media clip {id}: {asset}"));
        }
    }
    if media.kind == MediaKind::Avi && media.assets.len() != 1 {
        return fail(format!(
            "AVI media clip {id} must reference exactly 1 asset"
        ));
    }
    if media.kind == MediaKind::FrameSequence && media.assets.len() as u64 != media.frames {
        return fail(format!(
            "frame sequence media clip {id} asset count ({}) does not match frames ({})",
            media.assets.len(),
            media.frames
        ));
    }
    Ok(())
}

pub(crate) fn validate_edit_entry(
    scene: &Scene,
    id: &str,
    edit: &EditTimelineDoc,
) -> std::result::Result<(), SceneError> {
    if !valid_id(id) {
        return fail(format!("invalid edit timeline ID: {id}"));
    }
    validate_edit_settings(
        edit.fps_num,
        edit.fps_den,
        edit.width,
        edit.height,
        edit.sample_rate,
    )
    .map_err(|e| SceneError(e.message))?;
    if edit.clips.len() > MAX_CLIPS_PER_EDIT {
        return fail(format!(
            "edit {id} has too many clips: {}, limit is {MAX_CLIPS_PER_EDIT}",
            edit.clips.len()
        ));
    }
    if edit.transitions.len() > MAX_TRANSITIONS_PER_EDIT {
        return fail(format!(
            "edit {id} has too many transitions: {}, limit is {MAX_TRANSITIONS_PER_EDIT}",
            edit.transitions.len()
        ));
    }
    for (cid, clip) in &edit.clips {
        if cid != &clip.id || !valid_id(cid) || !valid_id(&clip.track) {
            return fail(format!("invalid clip ID or track in edit {id}: {cid}"));
        }
        let Some(kind) = parse_track_kind(&clip.track) else {
            return fail(format!(
                "invalid track name {} in edit {id}",
                quoted(&clip.track)
            ));
        };
        validate_clip_params(clip.frames, clip.speed, clip.gain_db, clip.pan)
            .map_err(|e| SceneError(e.message))?;
        check_clip_timeline_bounds(clip.at, clip.frames).map_err(|e| SceneError(e.message))?;
        check_clip_source_range(
            scene,
            edit,
            kind,
            &clip.media,
            clip.source_start,
            clip.frames,
            clip.speed,
        )
        .map_err(|e| SceneError(e.message))?;
        check_track_overlaps(edit, clip).map_err(|e| SceneError(e.message))?;
    }
    let mut seen_tr = BTreeSet::new();
    for tr in &edit.transitions {
        if !valid_id(&tr.id) || !seen_tr.insert(tr.id.as_str()) {
            return fail(format!(
                "invalid or duplicate transition ID {} in edit {id}",
                tr.id
            ));
        }
        if tr.frames == 0 || tr.end_frame != tr.start_frame.saturating_add(tr.frames) {
            return fail(format!("invalid transition window {} in edit {id}", tr.id));
        }
        let Some(from_clip) = edit.clips.get(&tr.from) else {
            return fail(format!(
                "transition {} references missing from clip {}",
                tr.id, tr.from
            ));
        };
        let Some(to_clip) = edit.clips.get(&tr.to) else {
            return fail(format!(
                "transition {} references missing to clip {}",
                tr.id, tr.to
            ));
        };
        if from_clip.track != to_clip.track {
            return fail(format!(
                "transition {} clips must be on the same track",
                tr.id
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate(scene: &Scene) -> std::result::Result<(), SceneError> {
    if scene.media_clips.len() > MAX_MEDIA_CLIPS {
        return fail(format!(
            "too many media clips: {}, limit is {MAX_MEDIA_CLIPS}",
            scene.media_clips.len()
        ));
    }
    for (id, media) in &scene.media_clips {
        validate_media_entry(id, media)?;
    }
    if scene.edits.len() > MAX_EDITS {
        return fail(format!(
            "too many edit timelines: {}, limit is {MAX_EDITS}",
            scene.edits.len()
        ));
    }
    for (id, edit) in &scene.edits {
        validate_edit_entry(scene, id, edit)?;
    }
    Ok(())
}
