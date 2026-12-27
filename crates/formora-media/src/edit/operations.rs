//! Registered video editing and audio mixdown operations for `formora-media`.
//! See `docs/video-editing.md`.
use crate::avi::{MAX_AVI_BYTES, VideoCodec, demux_avi, encode_video_frame, mux_avi};
use crate::edit::compositor::{
    decode_exr_linear_rgba, decode_png_linear_rgba, render_edit_video_frames,
};
use crate::edit::mixer::mix_edit_audio;
use formora_audio::wav::{
    SoundBuffer, WavOutputFormat, decode_wav, encode_wav_stereo, write_file_atomic,
};
use formora_core::edit_timeline::{
    DEFAULT_EDIT_FPS_DEN, DEFAULT_EDIT_FPS_NUM, DEFAULT_EDIT_HEIGHT, DEFAULT_EDIT_SAMPLE_RATE,
    DEFAULT_EDIT_WIDTH, EditClipDoc, EditTimelineDoc, EditTransitionDoc, FrameSequenceFormat,
    MAX_CLIPS_PER_EDIT, MAX_EDIT_FRAMES, MAX_EDIT_SIDE, MAX_EDITS, MAX_MEDIA_CLIPS,
    MAX_TRANSITIONS_PER_EDIT, MediaAssetDoc, MediaKind, TrackKind, TransitionKind,
    check_clip_source_range, check_clip_timeline_bounds, check_track_overlaps, frame_to_sample,
    parse_track_kind, validate_clip_params, validate_edit_settings,
};

const MAX_FRAME_FILE_BYTES: u64 = 256 * 1024 * 1024;
use formora_core::error::{Code, Error, quoted};
use formora_core::operation::{
    EditContext, ExternalContext, Operation, RegistrationError, Registry, Result, Warning,
};
use formora_core::project::AssetId;
use formora_core::scene::{Scene, check_new_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

/// Registers the 8 video editing and audio mixdown operations.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let edit_48 = || {
        (
            "edit.create",
            json!({"id": "cut", "fps_num": 48, "fps_den": 1, "width": 32, "height": 18, "sample_rate": 48000}),
        )
    };
    let import_beep = || {
        (
            "audio.import",
            json!({"id": "beep", "file": "audio/beep.wav"}),
        )
    };
    let import_frames = || {
        (
            "media.import",
            json!({"file": "video/frames", "id": "shot_a"}),
        )
    };
    let add_audio_2 = || {
        (
            "edit.add_clip",
            json!({"edit": "cut", "id": "c1", "track": "a1", "media": "beep", "at": 0, "source_start": 0, "frames": 2}),
        )
    };

    for operation in [
        Operation::edit(
            "edit.create",
            "Create a multi-track video/audio edit timeline with FPS, dimensions, and sample rate",
            edit_create,
        )
        .example(json!({
            "id": "cut",
            "fps_num": 24,
            "fps_den": 1,
            "width": 640,
            "height": 360,
            "sample_rate": 48000
        })),
        Operation::edit(
            "media.import",
            "Import an AVI video or ordered PNG/EXR frame sequence into content-addressed assets",
            media_import,
        )
        .example(json!({"file": "video/frames", "id": "shot_a"})),
        Operation::edit(
            "edit.add_clip",
            "Place a video or audio clip onto an edit timeline track",
            edit_add_clip,
        )
        .example_after(
            [edit_48(), import_frames()],
            json!({
                "edit": "cut",
                "id": "c1",
                "track": "v1",
                "media": "shot_a",
                "at": 0,
                "source_start": 0,
                "frames": 1
            }),
        ),
        Operation::edit(
            "edit.split_clip",
            "Split a timeline clip into two contiguous clips at a timeline frame",
            edit_split_clip,
        )
        .example_after(
            [edit_48(), import_beep(), add_audio_2()],
            json!({"edit": "cut", "clip": "c1", "frame": 1}),
        ),
        Operation::edit(
            "edit.update_clip",
            "Trim, move, or update speed, gain, pan, and fades on an edit clip",
            edit_update_clip,
        )
        .example_after(
            [edit_48(), import_beep(), add_audio_2()],
            json!({"edit": "cut", "clip": "c1", "gain_db": -6.0, "fade_in_frames": 1}),
        ),
        Operation::edit(
            "edit.add_transition",
            "Add a cross, wipe, or audio_crossfade transition between two clips on the same track",
            edit_add_transition,
        )
        .example_after(
            [
                edit_48(),
                import_beep(),
                (
                    "edit.add_clip",
                    json!({"edit": "cut", "id": "a1", "track": "a1", "media": "beep", "at": 0, "frames": 1}),
                ),
                (
                    "edit.add_clip",
                    json!({"edit": "cut", "id": "a2", "track": "a1", "media": "beep", "at": 1, "frames": 1}),
                ),
            ],
            json!({
                "edit": "cut",
                "from": "a1",
                "to": "a2",
                "kind": "audio_crossfade",
                "frames": 1
            }),
        ),
        Operation::external(
            "audio.mixdown",
            "Mix all audio tracks of an edit timeline into a stereo WAV and report peak, RMS, and clipped samples",
            audio_mixdown,
        )
        .example_after(
            [edit_48(), import_beep(), add_audio_2()],
            json!({"edit": "cut", "output": "mixdown_out.wav"}),
        ),
        Operation::external(
            "edit.render",
            "Composite video tracks, mix audio tracks, and render an edit timeline to an AVI file",
            edit_render,
        )
        .example_after(
            [
                edit_48(),
                import_frames(),
                (
                    "edit.add_clip",
                    json!({"edit": "cut", "id": "v1", "track": "v1", "media": "shot_a", "at": 0, "frames": 1}),
                ),
            ],
            json!({"edit": "cut", "output": "edit_out.avi", "codec": "png"}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

fn require_edit<'a>(scene: &'a Scene, path: &str, id: &str) -> Result<&'a EditTimelineDoc> {
    scene.edits.get(id).ok_or_else(|| {
        Error::new(
            Code::EditNotFound,
            path,
            format!("edit timeline {} does not exist", quoted(id)),
        )
        .hint("create it with edit.create")
    })
}

fn require_track_kind(track: &str) -> Result<TrackKind> {
    check_new_id("/track", track).map_err(|e| {
        Error::new(Code::EditInvalidParameter, "/track", e.message)
            .hint("name video tracks starting with 'v' (e.g. v1) and audio tracks starting with 'a' (e.g. a1)")
    })?;
    parse_track_kind(track).ok_or_else(|| {
        Error::new(
            Code::EditInvalidParameter,
            "/track",
            format!("cannot infer track kind from track name {}", quoted(track)),
        )
        .hint("name video tracks starting with 'v' (e.g. v1, v2) and audio tracks starting with 'a' (e.g. a1, a2)")
    })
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

fn default_fps_num() -> u64 {
    DEFAULT_EDIT_FPS_NUM
}
fn default_fps_den() -> u64 {
    DEFAULT_EDIT_FPS_DEN
}
fn default_width() -> u32 {
    DEFAULT_EDIT_WIDTH
}
fn default_height() -> u32 {
    DEFAULT_EDIT_HEIGHT
}
fn default_sample_rate() -> u32 {
    DEFAULT_EDIT_SAMPLE_RATE
}
fn default_speed() -> f64 {
    1.0
}
fn default_render_codec() -> String {
    "png".into()
}
fn default_quality() -> u8 {
    90
}

// ---- edit.create ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EditCreateInput {
    /// New edit timeline ID.
    id: String,
    /// Rational frame rate numerator (default `24`).
    #[serde(default = "default_fps_num")]
    fps_num: u64,
    /// Rational frame rate denominator (default `1`).
    #[serde(default = "default_fps_den")]
    fps_den: u64,
    /// Output width in pixels (`1..=8192`, default `640`).
    #[serde(default = "default_width")]
    width: u32,
    /// Output height in pixels (`1..=8192`, default `360`).
    #[serde(default = "default_height")]
    height: u32,
    /// Audio mix sample rate in Hz (`1..=384000`, default `48000`).
    #[serde(default = "default_sample_rate")]
    sample_rate: u32,
}

#[derive(Serialize, JsonSchema)]
struct EditCreateResult {
    id: String,
    fps_num: u64,
    fps_den: u64,
    width: u32,
    height: u32,
    sample_rate: u32,
}

fn edit_create(cx: &mut EditContext, input: EditCreateInput) -> Result<EditCreateResult> {
    check_new_id("/id", &input.id)
        .map_err(|e| Error::new(Code::EditInvalidParameter, "/id", e.message))?;
    validate_edit_settings(
        input.fps_num,
        input.fps_den,
        input.width,
        input.height,
        input.sample_rate,
    )?;
    let scene = cx.scene_mut();
    if scene.edits.contains_key(&input.id) {
        return Err(Error::new(
            Code::EditExists,
            "/id",
            format!("edit timeline {} already exists", quoted(&input.id)),
        )
        .hint("choose a different edit timeline ID"));
    }
    if scene.edits.len() >= MAX_EDITS {
        return Err(Error::new(
            Code::LimitExceeded,
            "/id",
            format!("at most {MAX_EDITS} edit timelines are allowed"),
        ));
    }
    scene.edits.insert(
        input.id.clone(),
        EditTimelineDoc {
            fps_num: input.fps_num,
            fps_den: input.fps_den,
            width: input.width,
            height: input.height,
            sample_rate: input.sample_rate,
            clips: BTreeMap::new(),
            transitions: Vec::new(),
        },
    );
    Ok(EditCreateResult {
        id: input.id,
        fps_num: input.fps_num,
        fps_den: input.fps_den,
        width: input.width,
        height: input.height,
        sample_rate: input.sample_rate,
    })
}

// ---- media.import ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MediaImportInput {
    /// Path to an AVI file (`MJPG`/`MPNG`) or a directory of ordered PNG/EXR frames.
    file: PathBuf,
    /// New media clip ID.
    id: String,
}

#[derive(Serialize, JsonSchema)]
struct MediaImportResult {
    id: String,
    kind: MediaKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    frame_format: Option<FrameSequenceFormat>,
    width: u32,
    height: u32,
    frames: u64,
    has_audio: bool,
    size_bytes: u64,
    assets: Vec<String>,
}

fn unsupported_media(msg: impl Into<String>) -> Error {
    Error::new(Code::MediaUnsupportedFormat, "/file", msg)
        .hint("import an AVI (MJPG/MPNG) file or a directory of ordered PNG or EXR frames")
}

fn media_import(cx: &mut EditContext, input: MediaImportInput) -> Result<MediaImportResult> {
    check_new_id("/id", &input.id)?;
    if cx.scene().media_clips.contains_key(&input.id) {
        return Err(Error::new(
            Code::MediaExists,
            "/id",
            format!("media clip {} already exists", quoted(&input.id)),
        )
        .hint("choose a different media ID"));
    }
    if cx.scene().media_clips.len() >= MAX_MEDIA_CLIPS {
        return Err(Error::new(
            Code::LimitExceeded,
            "/id",
            format!("at most {MAX_MEDIA_CLIPS} media clips are allowed"),
        ));
    }

    let path = &input.file;
    let meta = fs::metadata(path).map_err(|e| {
        unsupported_media(format!(
            "cannot access media path {}: {e}",
            quoted(&path.to_string_lossy())
        ))
    })?;

    let doc = if meta.is_file() {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if ext != "avi" {
            return Err(unsupported_media(format!(
                "unsupported media file extension {}",
                quoted(&ext)
            )));
        }
        if meta.len() >= MAX_AVI_BYTES {
            return Err(Error::new(
                Code::VideoTooLarge,
                "/file",
                format!("AVI file exceeds 2 GiB limit ({MAX_AVI_BYTES} bytes)"),
            ));
        }
        let bytes =
            fs::read(path).map_err(|e| unsupported_media(format!("cannot read AVI file: {e}")))?;
        let demux = demux_avi(&bytes).map_err(|e| {
            unsupported_media(format!("invalid or unsupported AVI file: {}", e.message))
        })?;
        if demux.probe.frames == 0
            || demux.probe.width == 0
            || demux.probe.width > MAX_EDIT_SIDE
            || demux.probe.height == 0
            || demux.probe.height > MAX_EDIT_SIDE
        {
            return Err(unsupported_media(
                "AVI file has invalid dimensions or zero frames",
            ));
        }
        let size_bytes = bytes.len() as u64;
        let asset_id = cx.add_asset(bytes)?;
        let audio_frames = demux.audio.as_ref().map(|a| {
            let ba = u64::from(a.channels) * 2;
            if ba > 0 {
                (a.pcm_s16le.len() as u64) / ba
            } else {
                0
            }
        });
        MediaAssetDoc {
            kind: MediaKind::Avi,
            assets: vec![asset_id.to_string()],
            frame_format: None,
            width: demux.probe.width,
            height: demux.probe.height,
            frames: demux.probe.frames,
            fps_num: Some(demux.probe.fps_num),
            fps_den: Some(demux.probe.fps_den),
            has_audio: demux.probe.has_audio,
            audio_sample_rate: demux.probe.sample_rate,
            audio_channels: demux.probe.channels,
            audio_frames,
            size_bytes,
        }
    } else if meta.is_dir() {
        let mut entries: Vec<PathBuf> = fs::read_dir(path)
            .map_err(|e| unsupported_media(format!("cannot read directory: {e}")))?
            .filter_map(|e| e.ok().map(|ent| ent.path()))
            .filter(|p| p.is_file())
            .collect();
        entries.sort();
        if entries.is_empty() {
            return Err(unsupported_media(format!(
                "frame directory {} is empty",
                quoted(&path.to_string_lossy())
            )));
        }
        if entries.len() as u64 > MAX_EDIT_FRAMES {
            return Err(Error::new(
                Code::LimitExceeded,
                "/file",
                format!(
                    "frame directory has {} frames, exceeding limit {MAX_EDIT_FRAMES}",
                    entries.len()
                ),
            ));
        }
        let mut format: Option<FrameSequenceFormat> = None;
        let mut width = 0u32;
        let mut height = 0u32;
        let mut size_bytes = 0u64;
        let mut assets = Vec::with_capacity(entries.len());

        for frame_path in &entries {
            let ext = frame_path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            let this_fmt = match ext.as_str() {
                "png" => FrameSequenceFormat::Png,
                "exr" => FrameSequenceFormat::Exr,
                other => {
                    return Err(unsupported_media(format!(
                        "unsupported frame file {} (extension {})",
                        quoted(&frame_path.to_string_lossy()),
                        quoted(other)
                    )));
                }
            };
            if let Some(prev) = format {
                if prev != this_fmt {
                    return Err(unsupported_media(
                        "frame directory mixes PNG and EXR files; use a single format",
                    ));
                }
            } else {
                format = Some(this_fmt);
            }
            let frame_meta = fs::metadata(frame_path)
                .map_err(|e| unsupported_media(format!("cannot stat frame: {e}")))?;
            if frame_meta.len() > MAX_FRAME_FILE_BYTES {
                return Err(Error::new(
                    Code::LimitExceeded,
                    "/file",
                    format!(
                        "frame {} is {} bytes, exceeding 256 MiB limit ({MAX_FRAME_FILE_BYTES} bytes)",
                        quoted(&frame_path.to_string_lossy()),
                        frame_meta.len()
                    ),
                ));
            }
            let bytes = fs::read(frame_path)
                .map_err(|e| unsupported_media(format!("cannot read frame: {e}")))?;
            let (fw, fh) = match this_fmt {
                FrameSequenceFormat::Png => {
                    let img = decode_png_linear_rgba(&bytes)?;
                    (img.width, img.height)
                }
                FrameSequenceFormat::Exr => {
                    let img = decode_exr_linear_rgba(&bytes)?;
                    (img.width, img.height)
                }
            };
            if fw == 0 || fh == 0 || fw > MAX_EDIT_SIDE || fh > MAX_EDIT_SIDE {
                return Err(unsupported_media(format!(
                    "frame dimensions {fw}x{fh} must be in 1..={MAX_EDIT_SIDE}"
                )));
            }
            if width == 0 {
                width = fw;
                height = fh;
            } else if (fw, fh) != (width, height) {
                return Err(Error::new(
                    Code::ImageSizeMismatch,
                    "/file",
                    format!(
                        "frame {} dimensions {fw}x{fh} do not match first frame {width}x{height}",
                        quoted(&frame_path.to_string_lossy())
                    ),
                ));
            }
            size_bytes = size_bytes.saturating_add(bytes.len() as u64);
            let asset_id = cx.add_asset(bytes)?;
            assets.push(asset_id.to_string());
        }

        MediaAssetDoc {
            kind: MediaKind::FrameSequence,
            frames: assets.len() as u64,
            assets,
            frame_format: format,
            width,
            height,
            fps_num: None,
            fps_den: None,
            has_audio: false,
            audio_sample_rate: None,
            audio_channels: None,
            audio_frames: None,
            size_bytes,
        }
    } else {
        return Err(unsupported_media(
            "media path must be a regular AVI file or directory of PNG/EXR frames",
        ));
    };

    let result = MediaImportResult {
        id: input.id.clone(),
        kind: doc.kind,
        frame_format: doc.frame_format,
        width: doc.width,
        height: doc.height,
        frames: doc.frames,
        has_audio: doc.has_audio,
        size_bytes: doc.size_bytes,
        assets: doc.assets.clone(),
    };
    cx.scene_mut().media_clips.insert(input.id, doc);
    Ok(result)
}

// ---- edit.add_clip ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EditAddClipInput {
    /// Existing edit timeline ID.
    edit: String,
    /// Optional explicit clip ID (auto-generated deterministically as `c1`, `c2`, ... if omitted).
    #[serde(default)]
    id: Option<String>,
    /// Track name (`v*` for video tracks, `a*` for audio tracks).
    track: String,
    /// Media clip ID (from `media.import`) or audio sound ID (from `audio.import`).
    media: String,
    /// Zero-based timeline start frame.
    at: u64,
    /// Zero-based source start offset in timeline frames (default `0`).
    #[serde(default)]
    source_start: u64,
    /// Clip duration on the timeline in frames (defaults to remaining source duration).
    #[serde(default)]
    frames: Option<u64>,
    /// Constant playback speed multiplier (`0.1..=10.0`, default `1.0`).
    #[serde(default = "default_speed")]
    speed: f64,
    /// Audio gain in dB (`-96.0..=24.0`, default `0.0`).
    #[serde(default)]
    gain_db: f64,
    /// Equal-power stereo pan (`-1.0..=1.0`, default `0.0`).
    #[serde(default)]
    pan: f64,
    /// Linear fade-in duration in timeline frames (default `0`).
    #[serde(default)]
    fade_in_frames: u64,
    /// Linear fade-out duration in timeline frames (default `0`).
    #[serde(default)]
    fade_out_frames: u64,
}

#[derive(Serialize, JsonSchema)]
struct EditClipResult {
    edit: String,
    clip: EditClipDoc,
}

fn default_remaining_frames(
    scene: &Scene,
    edit: &EditTimelineDoc,
    track_kind: TrackKind,
    media_id: &str,
    source_start: u64,
    speed: f64,
) -> Result<u64> {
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
            if source_start >= media.frames {
                return Err(Error::new(
                    Code::EditSourceOutOfRange,
                    "/source_start",
                    format!(
                        "source_start {source_start} is beyond media {} length ({} frames)",
                        quoted(media_id),
                        media.frames
                    ),
                ));
            }
            let rem = media.frames - source_start;
            let frames = libm::floor((rem as f64) / speed) as u64;
            if frames == 0 {
                return Err(Error::new(
                    Code::EditSourceOutOfRange,
                    "/frames",
                    "remaining media duration is less than 1 timeline frame at this speed",
                ));
            }
            Ok(frames)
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
            let src_start_samples =
                frame_to_sample(source_start, edit.sample_rate, edit.fps_num, edit.fps_den) as f64;
            let total_edit_samples =
                (src_frames as f64) * (f64::from(edit.sample_rate) / f64::from(src_rate.max(1)));
            if src_start_samples >= total_edit_samples {
                return Err(Error::new(
                    Code::EditSourceOutOfRange,
                    "/source_start",
                    "source_start is beyond audio length",
                ));
            }
            let rem_edit_samples = (total_edit_samples - src_start_samples) / speed;
            let samples_per_frame =
                (f64::from(edit.sample_rate) * (edit.fps_den as f64)) / (edit.fps_num as f64);
            let frames = libm::floor(rem_edit_samples / samples_per_frame) as u64;
            if frames == 0 {
                return Err(Error::new(
                    Code::EditSourceOutOfRange,
                    "/frames",
                    "remaining audio duration is less than 1 timeline frame at this speed",
                ));
            }
            Ok(frames)
        }
    }
}

fn edit_add_clip(cx: &mut EditContext, input: EditAddClipInput) -> Result<EditClipResult> {
    let track_kind = require_track_kind(&input.track)?;
    let scene = cx.scene();
    let edit = require_edit(scene, "/edit", &input.edit)?;
    if edit.clips.len() >= MAX_CLIPS_PER_EDIT {
        return Err(Error::new(
            Code::LimitExceeded,
            "/edit",
            format!("edit timeline has reached {MAX_CLIPS_PER_EDIT} clips"),
        ));
    }
    let clip_id = match input.id {
        Some(id) => {
            check_new_id("/id", &id)
                .map_err(|e| Error::new(Code::EditInvalidParameter, "/id", e.message))?;
            if edit.clips.contains_key(&id) {
                return Err(Error::new(
                    Code::EditInvalidParameter,
                    "/id",
                    format!(
                        "clip {} already exists in edit {}",
                        quoted(&id),
                        quoted(&input.edit)
                    ),
                )
                .hint("choose a unique clip ID"));
            }
            id
        }
        None => edit.next_clip_id(),
    };

    if !input.speed.is_finite()
        || !(formora_core::edit_timeline::MIN_CLIP_SPEED
            ..=formora_core::edit_timeline::MAX_CLIP_SPEED)
            .contains(&input.speed)
    {
        return Err(Error::new(
            Code::EditInvalidParameter,
            "/speed",
            format!(
                "speed must be finite and in 0.1..=10.0, got {}",
                input.speed
            ),
        ));
    }

    let frames = match input.frames {
        Some(f) => f,
        None => default_remaining_frames(
            scene,
            edit,
            track_kind,
            &input.media,
            input.source_start,
            input.speed,
        )?,
    };
    validate_clip_params(frames, input.speed, input.gain_db, input.pan)?;
    check_clip_timeline_bounds(input.at, frames)?;
    check_clip_source_range(
        scene,
        edit,
        track_kind,
        &input.media,
        input.source_start,
        frames,
        input.speed,
    )?;

    let clip = EditClipDoc {
        id: clip_id.clone(),
        track: input.track,
        media: input.media,
        at: input.at,
        source_start: input.source_start,
        frames,
        speed: input.speed,
        gain_db: if input.gain_db == 0.0 {
            0.0
        } else {
            input.gain_db
        },
        pan: if input.pan == 0.0 { 0.0 } else { input.pan },
        fade_in_frames: input.fade_in_frames,
        fade_out_frames: input.fade_out_frames,
    };
    check_track_overlaps(edit, &clip)?;

    if let Some(target_edit) = cx.scene_mut().edits.get_mut(&input.edit) {
        target_edit.clips.insert(clip_id, clip.clone());
    }
    Ok(EditClipResult {
        edit: input.edit,
        clip,
    })
}

// ---- edit.split_clip ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EditSplitClipInput {
    /// Existing edit timeline ID.
    edit: String,
    /// Existing clip ID to split.
    clip: String,
    /// Timeline frame strictly inside `(clip.at, clip.at + clip.frames)`.
    frame: u64,
}

#[derive(Serialize, JsonSchema)]
struct EditSplitResult {
    edit: String,
    left: EditClipDoc,
    right: EditClipDoc,
}

fn edit_split_clip(cx: &mut EditContext, input: EditSplitClipInput) -> Result<EditSplitResult> {
    let scene = cx.scene();
    let edit = require_edit(scene, "/edit", &input.edit)?;
    let orig = edit.clips.get(&input.clip).ok_or_else(|| {
        Error::new(
            Code::EditClipNotFound,
            "/clip",
            format!(
                "clip {} does not exist in edit {}",
                quoted(&input.clip),
                quoted(&input.edit)
            ),
        )
    })?;
    if edit.clips.len() >= MAX_CLIPS_PER_EDIT {
        return Err(Error::new(
            Code::LimitExceeded,
            "/edit",
            format!("edit timeline has reached {MAX_CLIPS_PER_EDIT} clips"),
        ));
    }
    let clip_end = orig.end();
    if input.frame <= orig.at || input.frame >= clip_end {
        return Err(Error::new(
            Code::EditInvalidParameter,
            "/frame",
            format!(
                "split frame {} must be strictly inside clip {} range ({}..{clip_end})",
                input.frame,
                quoted(&orig.id),
                orig.at
            ),
        ));
    }
    let left_frames = input.frame - orig.at;
    let right_frames = clip_end - input.frame;
    let src_offset = libm::floor((left_frames as f64) * orig.speed) as u64;

    // Validate transition interactions: refuse splits inside transition windows or leaving
    // a transition-linked clip shorter than its transition length.
    let mut repoint_from: Vec<usize> = Vec::new();
    for (idx, tr) in edit.transitions.iter().enumerate() {
        if tr.from == orig.id {
            if input.frame > tr.start_frame {
                return Err(Error::new(
                    Code::EditInvalidParameter,
                    "/frame",
                    format!(
                        "cannot split clip {} at frame {} inside or after transition {} start {}",
                        quoted(&orig.id),
                        input.frame,
                        quoted(&tr.id),
                        tr.start_frame
                    ),
                ));
            }
            if right_frames < tr.frames {
                return Err(Error::new(
                    Code::EditInvalidParameter,
                    "/frame",
                    format!(
                        "splitting clip {} at frame {} would leave right clip shorter than transition {} ({} frames)",
                        quoted(&orig.id),
                        input.frame,
                        quoted(&tr.id),
                        tr.frames
                    ),
                ));
            }
            repoint_from.push(idx);
        } else if tr.to == orig.id {
            if input.frame < tr.end_frame {
                return Err(Error::new(
                    Code::EditInvalidParameter,
                    "/frame",
                    format!(
                        "cannot split clip {} at frame {} inside or before transition {} end {}",
                        quoted(&orig.id),
                        input.frame,
                        quoted(&tr.id),
                        tr.end_frame
                    ),
                ));
            }
            if left_frames < tr.frames {
                return Err(Error::new(
                    Code::EditInvalidParameter,
                    "/frame",
                    format!(
                        "splitting clip {} at frame {} would leave left clip shorter than transition {} ({} frames)",
                        quoted(&orig.id),
                        input.frame,
                        quoted(&tr.id),
                        tr.frames
                    ),
                ));
            }
        }
    }

    let left = EditClipDoc {
        frames: left_frames,
        fade_out_frames: 0,
        ..orig.clone()
    };
    let right_id = edit.next_clip_id();
    let right = EditClipDoc {
        id: right_id.clone(),
        at: input.frame,
        source_start: orig.source_start.saturating_add(src_offset),
        frames: right_frames,
        fade_in_frames: 0,
        ..orig.clone()
    };

    let track_kind = require_track_kind(&orig.track)?;
    check_clip_source_range(
        scene,
        edit,
        track_kind,
        &left.media,
        left.source_start,
        left.frames,
        left.speed,
    )?;
    check_clip_source_range(
        scene,
        edit,
        track_kind,
        &right.media,
        right.source_start,
        right.frames,
        right.speed,
    )?;

    if let Some(target_edit) = cx.scene_mut().edits.get_mut(&input.edit) {
        target_edit.clips.insert(left.id.clone(), left.clone());
        target_edit.clips.insert(right_id.clone(), right.clone());
        for idx in repoint_from {
            if let Some(tr) = target_edit.transitions.get_mut(idx) {
                tr.from = right_id.clone();
            }
        }
    }
    Ok(EditSplitResult {
        edit: input.edit,
        left,
        right,
    })
}

// ---- edit.update_clip ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EditUpdateClipInput {
    /// Existing edit timeline ID.
    edit: String,
    /// Existing clip ID.
    clip: String,
    /// New timeline start frame.
    #[serde(default)]
    at: Option<u64>,
    /// New source start offset in timeline frames.
    #[serde(default)]
    source_start: Option<u64>,
    /// New timeline duration in frames.
    #[serde(default)]
    frames: Option<u64>,
    /// New constant playback speed multiplier (`0.1..=10.0`).
    #[serde(default)]
    speed: Option<f64>,
    /// New audio gain in dB (`-96.0..=24.0`).
    #[serde(default)]
    gain_db: Option<f64>,
    /// New equal-power stereo pan (`-1.0..=1.0`).
    #[serde(default)]
    pan: Option<f64>,
    /// New linear fade-in length in timeline frames.
    #[serde(default)]
    fade_in_frames: Option<u64>,
    /// New linear fade-out length in timeline frames.
    #[serde(default)]
    fade_out_frames: Option<u64>,
}

fn edit_update_clip(cx: &mut EditContext, input: EditUpdateClipInput) -> Result<EditClipResult> {
    let scene = cx.scene();
    let edit = require_edit(scene, "/edit", &input.edit)?;
    let orig = edit.clips.get(&input.clip).ok_or_else(|| {
        Error::new(
            Code::EditClipNotFound,
            "/clip",
            format!(
                "clip {} does not exist in edit {}",
                quoted(&input.clip),
                quoted(&input.edit)
            ),
        )
    })?;
    let mut updated = orig.clone();
    if let Some(v) = input.at {
        updated.at = v;
    }
    if let Some(v) = input.source_start {
        updated.source_start = v;
    }
    if let Some(v) = input.frames {
        updated.frames = v;
    }
    if let Some(v) = input.speed {
        updated.speed = v;
    }
    if let Some(v) = input.gain_db {
        updated.gain_db = if v == 0.0 { 0.0 } else { v };
    }
    if let Some(v) = input.pan {
        updated.pan = if v == 0.0 { 0.0 } else { v };
    }
    if let Some(v) = input.fade_in_frames {
        updated.fade_in_frames = v;
    }
    if let Some(v) = input.fade_out_frames {
        updated.fade_out_frames = v;
    }

    let track_kind = require_track_kind(&updated.track)?;
    validate_clip_params(updated.frames, updated.speed, updated.gain_db, updated.pan)?;
    check_clip_timeline_bounds(updated.at, updated.frames)?;
    check_clip_source_range(
        scene,
        edit,
        track_kind,
        &updated.media,
        updated.source_start,
        updated.frames,
        updated.speed,
    )?;
    check_track_overlaps(edit, &updated)?;

    if let Some(target_edit) = cx.scene_mut().edits.get_mut(&input.edit) {
        target_edit
            .clips
            .insert(updated.id.clone(), updated.clone());
    }
    Ok(EditClipResult {
        edit: input.edit,
        clip: updated,
    })
}

// ---- edit.add_transition ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EditAddTransitionInput {
    /// Existing edit timeline ID.
    edit: String,
    /// Earlier clip ID on the track.
    from: String,
    /// Later clip ID on the same track.
    to: String,
    /// Transition kind: `cross`, `wipe`, or `audio_crossfade`.
    kind: TransitionKind,
    /// Transition length in frames (`>= 1`).
    frames: u64,
}

#[derive(Serialize, JsonSchema)]
struct EditTransitionResult {
    edit: String,
    id: String,
    from: String,
    to: String,
    kind: TransitionKind,
    frames: u64,
    start_frame: u64,
    end_frame: u64,
}

fn edit_add_transition(
    cx: &mut EditContext,
    input: EditAddTransitionInput,
) -> Result<EditTransitionResult> {
    let scene = cx.scene();
    let edit = require_edit(scene, "/edit", &input.edit)?;
    if edit.transitions.len() >= MAX_TRANSITIONS_PER_EDIT {
        return Err(Error::new(
            Code::LimitExceeded,
            "/edit",
            format!("edit timeline has reached {MAX_TRANSITIONS_PER_EDIT} transitions"),
        ));
    }
    if input.frames == 0 {
        return Err(Error::new(
            Code::EditInvalidParameter,
            "/frames",
            "transition frames must be >= 1",
        ));
    }
    if input.from == input.to {
        return Err(Error::new(
            Code::EditInvalidParameter,
            "/to",
            "transition from and to clips must be distinct",
        ));
    }
    let from_clip = edit.clips.get(&input.from).ok_or_else(|| {
        Error::new(
            Code::EditClipNotFound,
            "/from",
            format!(
                "clip {} does not exist in edit {}",
                quoted(&input.from),
                quoted(&input.edit)
            ),
        )
    })?;
    let to_clip = edit.clips.get(&input.to).ok_or_else(|| {
        Error::new(
            Code::EditClipNotFound,
            "/to",
            format!(
                "clip {} does not exist in edit {}",
                quoted(&input.to),
                quoted(&input.edit)
            ),
        )
    })?;
    if from_clip.track != to_clip.track {
        return Err(Error::new(
            Code::EditInvalidParameter,
            "/to",
            format!(
                "transition clips must be on the same track (got {} and {})",
                quoted(&from_clip.track),
                quoted(&to_clip.track)
            ),
        ));
    }
    let track_kind = require_track_kind(&from_clip.track)?;
    match (track_kind, input.kind) {
        (TrackKind::Video, TransitionKind::AudioCrossfade) => {
            return Err(Error::new(
                Code::EditInvalidParameter,
                "/kind",
                "audio_crossfade cannot be placed on a video track",
            )
            .hint("use cross or wipe for video tracks"));
        }
        (TrackKind::Audio, TransitionKind::Cross | TransitionKind::Wipe) => {
            return Err(Error::new(
                Code::EditInvalidParameter,
                "/kind",
                "video transitions (cross/wipe) cannot be placed on an audio track",
            )
            .hint("use audio_crossfade for audio tracks"));
        }
        _ => {}
    }
    if input.frames > from_clip.frames || input.frames > to_clip.frames {
        return Err(Error::new(
            Code::EditInvalidParameter,
            "/frames",
            format!(
                "transition frames ({}) cannot exceed clip lengths ({} and {})",
                input.frames, from_clip.frames, to_clip.frames
            ),
        ));
    }
    if from_clip.at > to_clip.at {
        return Err(Error::new(
            Code::EditInvalidParameter,
            "/from",
            "from clip must start at or before to clip",
        ));
    }

    let from_end = from_clip.end();
    let (start_frame, end_frame) = match from_end.cmp(&to_clip.at) {
        std::cmp::Ordering::Equal => {
            // Adjacent clips: center transition window on the cut.
            let half = input.frames / 2;
            let start = to_clip.at.saturating_sub(half);
            (start, start.saturating_add(input.frames))
        }
        std::cmp::Ordering::Greater => {
            let overlap = from_end - to_clip.at;
            if overlap != input.frames {
                return Err(Error::new(
                    Code::EditInvalidParameter,
                    "/frames",
                    format!(
                        "clip overlap ({overlap} frames) does not match transition frames ({})",
                        input.frames
                    ),
                ));
            }
            (to_clip.at, from_end)
        }
        std::cmp::Ordering::Less => {
            return Err(Error::new(
                Code::EditInvalidParameter,
                "/to",
                "transition clips must be adjacent or overlapping",
            ));
        }
    };

    // Reject duplicate pair or overlapping transition window on the same track.
    for existing in &edit.transitions {
        let same_pair = (existing.from == input.from && existing.to == input.to)
            || (existing.from == input.to && existing.to == input.from);
        let same_track = edit
            .clips
            .get(&existing.from)
            .is_some_and(|c| c.track == from_clip.track);
        if same_pair
            || (same_track && start_frame < existing.end_frame && existing.start_frame < end_frame)
        {
            return Err(Error::new(
                Code::EditOverlap,
                "/from",
                format!(
                    "transition ({start_frame}..{end_frame}) overlaps existing transition {} ({}..{}) on track {}",
                    quoted(&existing.id),
                    existing.start_frame,
                    existing.end_frame,
                    quoted(&from_clip.track)
                ),
            )
            .hint("remove or shorten the conflicting transition"));
        }
    }

    let id = edit.next_transition_id();
    let doc = EditTransitionDoc {
        id: id.clone(),
        from: input.from.clone(),
        to: input.to.clone(),
        kind: input.kind,
        frames: input.frames,
        start_frame,
        end_frame,
    };
    if let Some(target_edit) = cx.scene_mut().edits.get_mut(&input.edit) {
        target_edit.transitions.push(doc);
    }
    Ok(EditTransitionResult {
        edit: input.edit,
        id,
        from: input.from,
        to: input.to,
        kind: input.kind,
        frames: input.frames,
        start_frame,
        end_frame,
    })
}

// ---- shared audio loader ----

fn load_audio_sources<F>(
    scene: &Scene,
    edit: &EditTimelineDoc,
    read_asset: F,
) -> Result<BTreeMap<String, SoundBuffer>>
where
    F: Fn(&AssetId) -> Result<Arc<[u8]>>,
{
    let mut sources = BTreeMap::new();
    for clip in edit.clips.values() {
        if parse_track_kind(&clip.track) != Some(TrackKind::Audio) {
            continue;
        }
        if sources.contains_key(&clip.media) {
            continue;
        }
        if let Some(sound) = scene.audio.sounds.get(&clip.media) {
            let asset_id: AssetId = sound.asset.parse()?;
            let bytes = read_asset(&asset_id)?;
            let buf = decode_wav(&bytes, "/media")?;
            sources.insert(clip.media.clone(), buf);
        } else if let Some(media) = scene.media_clips.get(&clip.media) {
            if !media.has_audio {
                return Err(Error::new(
                    Code::EditInvalidParameter,
                    "/media",
                    format!("media clip {} has no audio stream", quoted(&clip.media)),
                ));
            }
            let asset_id: AssetId = media.assets[0].parse()?;
            let bytes = read_asset(&asset_id)?;
            let demux = demux_avi(&bytes)?;
            let Some(audio) = demux.audio else {
                return Err(Error::new(
                    Code::EditInvalidParameter,
                    "/media",
                    format!("AVI clip {} has no audio stream", quoted(&clip.media)),
                ));
            };
            let samples: Vec<f32> = audio
                .pcm_s16le
                .chunks_exact(2)
                .map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32_768.0)
                .collect();
            let frames = samples.len() / usize::from(audio.channels.max(1));
            sources.insert(
                clip.media.clone(),
                SoundBuffer {
                    sample_rate: audio.sample_rate,
                    channels: audio.channels,
                    frames,
                    samples,
                },
            );
        } else {
            return Err(Error::new(
                Code::MediaNotFound,
                "/media",
                format!("audio/media asset {} does not exist", quoted(&clip.media)),
            ));
        }
    }
    Ok(sources)
}

// ---- audio.mixdown ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AudioMixdownInput {
    /// Existing edit timeline ID.
    edit: String,
    /// Output `.wav` file path.
    output: PathBuf,
    /// Replace an existing output file (default `false`).
    #[serde(default)]
    overwrite: bool,
}

#[derive(Serialize, JsonSchema)]
struct AudioMixdownResult {
    output: PathBuf,
    samples: u64,
    sample_rate: u32,
    channels: u16,
    peak: f64,
    rms: f64,
    clipped: u64,
}

fn audio_mixdown(cx: &mut ExternalContext, input: AudioMixdownInput) -> Result<AudioMixdownResult> {
    if cx.is_in_project(&input.output) {
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            "mixdown output path must be outside the source project folder",
        ));
    }
    let scene = cx.scene()?;
    let edit = require_edit(scene, "/edit", &input.edit)?;
    let sources = load_audio_sources(scene, edit, |id| cx.asset(id))?;
    let mix = mix_edit_audio(edit, &sources)?;

    let stereo_frames: Vec<[f64; 2]> = mix
        .buffer
        .samples
        .chunks_exact(2)
        .map(|s| [f64::from(s[0]), f64::from(s[1])])
        .collect();
    let (wav_bytes, _) =
        encode_wav_stereo(&stereo_frames, edit.sample_rate, WavOutputFormat::Pcm16)?;
    write_file_atomic(&input.output, &wav_bytes, input.overwrite)?;

    if mix.clipped > 0 {
        cx.warn(Warning {
            code: Code::AudioClipped,
            message: format!(
                "{} audio samples exceeded 0 dBFS and were clamped to [-1.0, 1.0]",
                mix.clipped
            ),
            path: "/output".into(),
        });
    }

    Ok(AudioMixdownResult {
        output: input.output,
        samples: mix.samples,
        sample_rate: edit.sample_rate,
        channels: 2,
        peak: mix.peak,
        rms: mix.rms,
        clipped: mix.clipped,
    })
}

// ---- edit.render ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EditRenderInput {
    /// Existing edit timeline ID.
    edit: String,
    /// Output `.avi` file path.
    output: PathBuf,
    /// Video codec (`png` or `mjpeg`, default `png`).
    #[serde(default = "default_render_codec")]
    codec: String,
    /// JPEG quality (`1..=100`, default `90`, used for `mjpeg`).
    #[serde(default = "default_quality")]
    quality: u8,
    /// Replace an existing output file (default `false`).
    #[serde(default)]
    overwrite: bool,
}

#[derive(Serialize, JsonSchema)]
struct EditRenderResult {
    output: PathBuf,
    bytes: u64,
    codec: String,
    width: u32,
    height: u32,
    frames: u64,
    fps_num: u64,
    fps_den: u64,
    has_audio: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    sample_rate: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    samples: Option<u64>,
    clipped: u64,
}

fn edit_render(cx: &mut ExternalContext, input: EditRenderInput) -> Result<EditRenderResult> {
    let codec = parse_codec(&input.codec)?;
    if !(1..=100).contains(&input.quality) {
        return Err(Error::new(
            Code::EditInvalidParameter,
            "/quality",
            format!("quality must be in 1..=100, got {}", input.quality),
        ));
    }
    if cx.is_in_project(&input.output) {
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            "rendered AVI output path must be outside the source project folder",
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

    let scene = cx.scene()?;
    let edit = require_edit(scene, "/edit", &input.edit)?;
    let total_frames = edit.total_frames();
    if total_frames == 0 {
        return Err(Error::new(
            Code::EditInvalidParameter,
            "/edit",
            format!(
                "edit timeline {} has no clips to render",
                quoted(&input.edit)
            ),
        ));
    }

    let rgb_frames = render_edit_video_frames(edit, &scene.media_clips, |id| cx.asset(id))?;
    let mut chunks = Vec::with_capacity(rgb_frames.len());
    for rgb in &rgb_frames {
        chunks.push(encode_video_frame(
            codec,
            edit.width,
            edit.height,
            rgb,
            input.quality,
        )?);
    }

    let has_audio_clips = edit
        .clips
        .values()
        .any(|c| parse_track_kind(&c.track) == Some(TrackKind::Audio));
    let (audio_buf, clipped, samples) = if has_audio_clips {
        let sources = load_audio_sources(scene, edit, |id| cx.asset(id))?;
        let mix = mix_edit_audio(edit, &sources)?;
        if mix.clipped > 0 {
            cx.warn(Warning {
                code: Code::AudioClipped,
                message: format!(
                    "{} audio samples exceeded 0 dBFS and were clamped to [-1.0, 1.0]",
                    mix.clipped
                ),
                path: "/output".into(),
            });
        }
        let s = mix.samples;
        let c = mix.clipped;
        (Some(mix.buffer), c, Some(s))
    } else {
        (None, 0, None)
    };

    let avi_bytes = mux_avi(
        edit.width,
        edit.height,
        edit.fps_num,
        edit.fps_den,
        codec,
        input.quality,
        &chunks,
        audio_buf.as_ref(),
    )?;
    write_file_atomic(&input.output, &avi_bytes, input.overwrite)?;

    Ok(EditRenderResult {
        output: input.output,
        bytes: avi_bytes.len() as u64,
        codec: codec.as_str().into(),
        width: edit.width,
        height: edit.height,
        frames: total_frames,
        fps_num: edit.fps_num,
        fps_den: edit.fps_den,
        has_audio: audio_buf.is_some(),
        sample_rate: audio_buf.as_ref().map(|_| edit.sample_rate),
        samples,
        clipped,
    })
}
