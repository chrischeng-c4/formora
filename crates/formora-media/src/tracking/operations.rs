//! Registered CLI/MCP operations for camera tracking (`tracking.*`).
//! See `docs/tracking-masks.md`.
use super::detect::detect_corners;
use super::lk::{Pyramid, track_point_pyramid};
use super::solve::solve_camera;
use super::{decode_exr_gray, decode_png_gray, load_clip_frame, rgb8_to_gray};
use crate::avi::{MAX_AVI_BYTES, VideoCodec, decode_video_frame, demux_avi};
use formora_core::anim::{Action, Channel, Extrapolation, Interpolation, Keyframe};
use formora_core::error::{Code, Error, quoted};
use formora_core::operation::{
    EditContext, Operation, RegistrationError, Registry, Result, Warning as OpWarning,
};
use formora_core::postfx::CameraLens;
use formora_core::scene::{Entity, EntityKind, Scene, Transform, check_new_id};
use formora_core::sequence::{ActionBinding, CameraCut, rational_seconds};
use formora_core::tracking_mask::{
    CameraSolution, ClipSource, FrameAssetRef, FrameImageFormat, HIGH_REPROJECTION_WARNING_PX,
    MAX_DETECT_CORNERS, MAX_OBSERVATIONS_PER_TRACK, MAX_TRACKING_FRAMES, MAX_TRACKS_PER_CLIP,
    Track2D, TrackObservation, TrackStatus, TrackingClipDoc, canon_f64,
};
use formora_core::transforms::TransformRotation;
use formora_render::exr_io::MAX_IMAGE_FILE_BYTES;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::PI;
use std::fs;
use std::path::{Path, PathBuf};

/// Registers all 6 `tracking.*` operations.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let example_clip = || {
        (
            "tracking.clip_add",
            json!({"id": "plate", "file": "video/sample.avi"}),
        )
    };
    let example_tracks = || {
        // 8 non-coplanar 3D points observed from two translated camera poses (Z-up, -Z forward).
        let pts: [[f64; 3]; 8] = [
            [-1.0, 4.0, -0.8],
            [1.0, 4.2, -0.6],
            [-1.2, 5.5, 0.9],
            [1.3, 5.0, 1.0],
            [-0.4, 3.8, 1.1],
            [0.5, 6.2, -1.1],
            [-0.8, 6.5, 0.2],
            [0.9, 4.7, -0.2],
        ];
        // Match tests/fixtures/video/sample.avi (8x8) with focal_length_mm=35, sensor_width_mm=36.
        let fx = (35.0 / 36.0) * 8.0;
        let cx = 4.0;
        let cy = 4.0;
        let mut tracks = serde_json::Map::new();
        for (i, &[x, y, z]) in pts.iter().enumerate() {
            // Frame 0: cam at (0, 0, 0) looking along +Y (right=+X, up=+Z, forward=+Y).
            let u0 = fx * (x / y) + cx;
            let v0 = fx * (-z / y) + cy;
            // Frame 1: cam translated by (+1.5, 0, 0).
            let u1 = fx * ((x - 1.5) / y) + cx;
            let v1 = fx * (-z / y) + cy;
            // Frame 2: cam translated by (+3.0, +0.5, +0.2).
            let u2 = fx * ((x - 3.0) / (y - 0.5)) + cx;
            let v2 = fx * (-(z - 0.2) / (y - 0.5)) + cy;
            tracks.insert(
                format!("t{}", i + 1),
                json!({
                    "observations": {
                        "0": [u0, v0],
                        "1": [u1, v1],
                        "2": [u2, v2]
                    }
                }),
            );
        }
        (
            "tracking.set_tracks",
            json!({"clip": "plate", "tracks": tracks}),
        )
    };
    let example_solve = || {
        (
            "tracking.solve",
            json!({"clip": "plate", "focal_length_mm": 35.0, "sensor_width_mm": 36.0, "seed": 1}),
        )
    };
    let example_seq = || {
        (
            "sequence.create",
            json!({"id": "main", "fps_num": 24, "fps_den": 1, "frames": 24}),
        )
    };

    for operation in [
        Operation::edit(
            "tracking.clip_add",
            "Import an AVI video or frame directory as a content-addressed tracking clip",
            tracking_clip_add,
        )
        .example(example_clip().1),
        Operation::edit(
            "tracking.detect",
            "Detect Shi-Tomasi feature points with quadratic subpixel refinement on a clip frame",
            tracking_detect,
        )
        .example_after(
            [example_clip()],
            json!({"clip": "plate", "frame": 0, "max": 20}),
        ),
        Operation::edit(
            "tracking.track",
            "Track feature points across frames with pyramidal Lucas-Kanade and ZNCC confidence",
            tracking_track,
        )
        .example_after(
            [example_clip(), example_tracks()],
            json!({"clip": "plate", "tracks": "all", "start": 0, "end": 0}),
        ),
        Operation::edit(
            "tracking.set_tracks",
            "Directly write or replace 2D feature track observations (frame -> [x, y])",
            tracking_set_tracks,
        )
        .example_after([example_clip()], example_tracks().1),
        Operation::edit(
            "tracking.solve",
            "Solve camera poses and 3D points deterministically with RANSAC and Bundle Adjustment",
            tracking_solve,
        )
        .example_after([example_clip(), example_tracks()], example_solve().1),
        Operation::edit(
            "tracking.apply",
            "Align scale/origin and apply solved camera animation curves to a sequence",
            tracking_apply,
        )
        .example_after(
            [
                example_clip(),
                example_tracks(),
                example_solve(),
                example_seq(),
            ],
            json!({
                "clip": "plate",
                "sequence": "main",
                "camera": "solved",
                "scale_tracks": "t1,t2",
                "distance_m": 1.0
            }),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

fn require_clip<'a>(scene: &'a Scene, path: &str, id: &str) -> Result<&'a TrackingClipDoc> {
    scene.tracking_clips.get(id).ok_or_else(|| {
        Error::new(
            Code::TrackingClipNotFound,
            path,
            format!("tracking clip {} does not exist", quoted(id)),
        )
        .hint("import it with tracking.clip_add")
    })
}

// ---- tracking.clip_add ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ClipAddInput {
    /// New tracking clip ID (`1..=128` of `A-Z a-z 0-9 _ -`).
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// Path to an AVI file (`MJPG`/`MPNG`) or a directory of PNG/EXR frames.
    file: PathBuf,
}

#[derive(Serialize, JsonSchema)]
struct ClipAddResult {
    id: String,
    kind: String,
    width: u32,
    height: u32,
    frames: u64,
    fps_num: u64,
    fps_den: u64,
}

fn tracking_clip_add(cx: &mut EditContext, input: ClipAddInput) -> Result<ClipAddResult> {
    check_new_id("/id", &input.id)?;
    if cx.scene().tracking_clips.contains_key(&input.id) {
        return Err(Error::new(
            Code::TrackingClipExists,
            "/id",
            format!("tracking clip {} already exists", quoted(&input.id)),
        )
        .hint("choose a different clip ID"));
    }

    let path = &input.file;
    let source = if path.is_dir() {
        ingest_frame_dir(cx, path)?
    } else if path.is_file() {
        ingest_avi_file(cx, path)?
    } else {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            "/file",
            format!("tracking clip source {} does not exist", path.display()),
        )
        .hint("pass a valid AVI file or directory of PNG/EXR frames"));
    };

    let res = ClipAddResult {
        id: input.id.clone(),
        kind: match &source {
            ClipSource::Avi { .. } => "avi".into(),
            ClipSource::FrameDir { .. } => "frame_dir".into(),
        },
        width: source.width(),
        height: source.height(),
        frames: source.frame_count(),
        fps_num: source.fps_num(),
        fps_den: source.fps_den(),
    };
    cx.scene_mut().tracking_clips.insert(
        input.id,
        TrackingClipDoc {
            source,
            tracks: BTreeMap::new(),
            solution: None,
        },
    );
    Ok(res)
}

fn read_bounded_file(path: &Path, max_bytes: u64, label: &str) -> Result<Vec<u8>> {
    let meta = fs::metadata(path).map_err(|e| {
        Error::new(
            Code::TrackingInvalidParameter,
            "/file",
            format!("cannot inspect {label} {}: {e}", path.display()),
        )
    })?;
    if !meta.is_file() {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            "/file",
            format!("{label} {} is not a regular file", path.display()),
        ));
    }
    if meta.len() > max_bytes {
        return Err(Error::new(
            Code::LimitExceeded,
            "/file",
            format!(
                "{label} {} is {} bytes, exceeding maximum {max_bytes} bytes",
                path.display(),
                meta.len()
            ),
        ));
    }
    fs::read(path).map_err(|e| {
        Error::new(
            Code::TrackingInvalidParameter,
            "/file",
            format!("cannot read {label} {}: {e}", path.display()),
        )
    })
}

fn ingest_avi_file(cx: &mut EditContext, path: &Path) -> Result<ClipSource> {
    let bytes = read_bounded_file(path, MAX_AVI_BYTES, "AVI file")?;
    let demux = demux_avi(&bytes)?;
    if demux.video_chunks.is_empty() {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            "/file",
            "AVI clip contains zero video frames",
        ));
    }
    // Validate first frame decodes cleanly via #190 decoder.
    let codec = VideoCodec::from_fourcc(match demux.probe.codec.as_str() {
        "mjpeg" => *b"MJPG",
        "png" => *b"MPNG",
        _ => *b"XXXX",
    })?;
    let (w, h, rgb) = decode_video_frame(codec, &demux.video_chunks[0])?;
    let _ = rgb8_to_gray(w, h, &rgb);
    let asset_id = cx.add_asset(bytes)?;
    Ok(ClipSource::Avi {
        asset: asset_id.to_string(),
        width: w,
        height: h,
        frame_count: demux.video_chunks.len() as u64,
        fps_num: demux.probe.fps_num.max(1),
        fps_den: demux.probe.fps_den.max(1),
    })
}

fn ingest_frame_dir(cx: &mut EditContext, dir: &Path) -> Result<ClipSource> {
    let mut entries: Vec<PathBuf> = Vec::new();
    let rd = fs::read_dir(dir).map_err(|e| {
        Error::new(
            Code::TrackingInvalidParameter,
            "/file",
            format!("cannot read frame directory {}: {e}", dir.display()),
        )
    })?;
    for entry in rd {
        let entry = entry.map_err(|e| {
            Error::new(
                Code::TrackingInvalidParameter,
                "/file",
                format!("failed listing frame directory {}: {e}", dir.display()),
            )
        })?;
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let ext = p
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase);
        if matches!(ext.as_deref(), Some("png" | "exr")) {
            if entries.len() >= MAX_TRACKING_FRAMES {
                return Err(Error::new(
                    Code::LimitExceeded,
                    "/file",
                    format!(
                        "frame directory {} exceeds maximum {MAX_TRACKING_FRAMES} frames",
                        dir.display()
                    ),
                ));
            }
            entries.push(p);
        }
    }
    entries.sort();
    if entries.is_empty() {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            "/file",
            format!("directory {} contains no PNG or EXR frames", dir.display()),
        ));
    }

    let mut width = 0u32;
    let mut height = 0u32;
    let mut refs = Vec::with_capacity(entries.len());
    for (idx, p) in entries.iter().enumerate() {
        let bytes = read_bounded_file(p, MAX_IMAGE_FILE_BYTES, "frame")?;
        let is_exr = p
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("exr"));
        let (fmt, img) = if is_exr {
            (FrameImageFormat::Exr, decode_exr_gray(&bytes, "/file")?)
        } else {
            (FrameImageFormat::Png, decode_png_gray(&bytes, "/file")?)
        };
        if idx == 0 {
            width = img.width;
            height = img.height;
        } else if img.width != width || img.height != height {
            return Err(Error::new(
                Code::TrackingInvalidParameter,
                "/file",
                format!(
                    "frame {} dimensions {}x{} do not match first frame {}x{}",
                    p.display(),
                    img.width,
                    img.height,
                    width,
                    height
                ),
            ));
        }
        let asset_id = cx.add_asset(bytes)?;
        refs.push(FrameAssetRef {
            frame: idx as u64,
            asset: asset_id.to_string(),
            format: fmt,
        });
    }

    Ok(ClipSource::FrameDir {
        width,
        height,
        fps_num: 24,
        fps_den: 1,
        frames: refs,
    })
}

// ---- tracking.detect ----

fn default_max_detect() -> usize {
    200
}

fn default_min_distance_px() -> f64 {
    8.0
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DetectInput {
    /// Existing tracking clip ID.
    clip: String,
    /// Zero-based frame index to detect corners on.
    frame: u64,
    /// Maximum number of corners to detect (`1..=10000`, default `200`).
    #[serde(default = "default_max_detect")]
    max: usize,
    /// Minimum pixel distance between detected corners (default `8.0`).
    #[serde(default = "default_min_distance_px")]
    min_distance_px: f64,
}

#[derive(Serialize, JsonSchema)]
struct DetectResult {
    clip: String,
    frame: u64,
    detected: usize,
    tracks: BTreeMap<String, [f64; 2]>,
}

fn tracking_detect(cx: &mut EditContext, input: DetectInput) -> Result<DetectResult> {
    if input.max == 0 || input.max > MAX_DETECT_CORNERS {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            "/max",
            format!("max must be in 1..={MAX_DETECT_CORNERS}, got {}", input.max),
        ));
    }
    if !input.min_distance_px.is_finite() || input.min_distance_px < 0.0 {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            "/min_distance_px",
            "min_distance_px must be finite and >= 0.0",
        ));
    }
    let source = require_clip(cx.scene(), "/clip", &input.clip)?
        .source
        .clone();
    if input.frame >= source.frame_count() {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            "/frame",
            format!(
                "frame {} is outside clip range 0..{}",
                input.frame,
                source.frame_count()
            ),
        ));
    }
    let img = load_clip_frame(&source, input.frame, &|id| {
        cx.asset(id).map(|arc| arc.to_vec())
    })?;
    let corners = detect_corners(&img, input.max, input.min_distance_px);

    let clip = cx
        .scene_mut()
        .tracking_clips
        .get_mut(&input.clip)
        .ok_or_else(|| Error::new(Code::TrackingClipNotFound, "/clip", "clip vanished"))?;
    let remaining = MAX_TRACKS_PER_CLIP.saturating_sub(clip.tracks.len());
    if corners.len() > remaining {
        return Err(Error::new(
            Code::LimitExceeded,
            "/max",
            format!(
                "adding {} detected tracks would exceed maximum {MAX_TRACKS_PER_CLIP} tracks per clip (currently {})",
                corners.len(),
                clip.tracks.len()
            ),
        ));
    }

    let mut next_num = 1u64;
    let mut added = BTreeMap::new();
    for c in corners {
        let tid = loop {
            let cand = format!("t{next_num}");
            let Some(inc) = next_num.checked_add(1) else {
                return Err(Error::new(
                    Code::LimitExceeded,
                    "/clip",
                    "exhausted numeric track ID space",
                ));
            };
            next_num = inc;
            if !clip.tracks.contains_key(&cand) {
                break cand;
            }
        };
        let x = canon_f64(c.x);
        let y = canon_f64(c.y);
        clip.tracks.insert(
            tid.clone(),
            Track2D {
                observations: vec![TrackObservation {
                    frame: input.frame,
                    x,
                    y,
                }],
                status: TrackStatus::Active,
                end_frame: None,
                last_confidence: None,
            },
        );
        added.insert(tid, [x, y]);
    }
    Ok(DetectResult {
        clip: input.clip,
        frame: input.frame,
        detected: added.len(),
        tracks: added,
    })
}

// ---- tracking.set_tracks ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TrackInput {
    /// Map of frame index (decimal string) to `[x, y]` pixel coordinates.
    observations: BTreeMap<String, [f64; 2]>,
    #[serde(default)]
    status: Option<TrackStatus>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetTracksInput {
    /// Existing tracking clip ID.
    clip: String,
    /// Map of track IDs to their 2D observations.
    tracks: BTreeMap<String, TrackInput>,
}

#[derive(Serialize, JsonSchema)]
struct SetTracksResult {
    clip: String,
    track_count: usize,
}

fn tracking_set_tracks(cx: &mut EditContext, input: SetTracksInput) -> Result<SetTracksResult> {
    let _ = require_clip(cx.scene(), "/clip", &input.clip)?;
    if input.tracks.len() > MAX_TRACKS_PER_CLIP {
        return Err(Error::new(
            Code::LimitExceeded,
            "/tracks",
            format!(
                "track count {} exceeds maximum {MAX_TRACKS_PER_CLIP}",
                input.tracks.len()
            ),
        ));
    }
    let mut parsed = BTreeMap::new();
    for (tid, tinput) in input.tracks {
        if check_new_id(&format!("/tracks/{tid}"), &tid).is_err() {
            return Err(Error::new(
                Code::TrackingInvalidParameter,
                format!("/tracks/{tid}"),
                format!("invalid track ID {}", quoted(&tid)),
            ));
        }
        if tinput.observations.len() > MAX_OBSERVATIONS_PER_TRACK {
            return Err(Error::new(
                Code::LimitExceeded,
                format!("/tracks/{tid}/observations"),
                format!(
                    "observation count {} exceeds maximum {MAX_OBSERVATIONS_PER_TRACK}",
                    tinput.observations.len()
                ),
            ));
        }
        let mut obs_vec = Vec::with_capacity(tinput.observations.len());
        let mut seen_frames = BTreeSet::new();
        for (frame_str, xy) in tinput.observations {
            let f = frame_str.parse::<u64>().map_err(|_| {
                Error::new(
                    Code::TrackingInvalidParameter,
                    format!("/tracks/{tid}/observations/{frame_str}"),
                    format!("invalid frame index {}", quoted(&frame_str)),
                )
            })?;
            if !seen_frames.insert(f) {
                return Err(Error::new(
                    Code::TrackingInvalidParameter,
                    format!("/tracks/{tid}/observations/{frame_str}"),
                    format!("duplicate observation for frame {f}"),
                ));
            }
            if !xy[0].is_finite() || !xy[1].is_finite() {
                return Err(Error::new(
                    Code::TrackingInvalidParameter,
                    format!("/tracks/{tid}/observations/{frame_str}"),
                    "observation coordinates must be finite numbers",
                ));
            }
            obs_vec.push(TrackObservation {
                frame: f,
                x: canon_f64(xy[0]),
                y: canon_f64(xy[1]),
            });
        }
        obs_vec.sort_by_key(|o| o.frame);
        parsed.insert(
            tid,
            Track2D {
                observations: obs_vec,
                status: tinput.status.unwrap_or(TrackStatus::Manual),
                end_frame: None,
                last_confidence: None,
            },
        );
    }

    let clip = cx
        .scene_mut()
        .tracking_clips
        .get_mut(&input.clip)
        .ok_or_else(|| Error::new(Code::TrackingClipNotFound, "/clip", "clip vanished"))?;
    clip.tracks = parsed;
    clip.solution = None;
    let track_count = clip.tracks.len();
    Ok(SetTracksResult {
        clip: input.clip,
        track_count,
    })
}

// ---- tracking.track ----

fn default_min_confidence() -> f64 {
    0.8
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TrackInputCmd {
    /// Existing tracking clip ID.
    clip: String,
    /// `"all"` or comma-separated track IDs (e.g. `"t1,t2"`).
    tracks: String,
    /// Inclusive starting frame index.
    start: u64,
    /// Inclusive ending frame index (`>= start`).
    end: u64,
    /// Minimum ZNCC confidence score (`0.0..=1.0`, default `0.8`). Tracks stop when confidence drops below.
    #[serde(default = "default_min_confidence")]
    min_confidence: f64,
}

#[derive(Serialize, JsonSchema)]
struct TrackResult {
    clip: String,
    start: u64,
    end: u64,
    tracked: usize,
    lost: usize,
    tracks: BTreeMap<String, Track2D>,
}

fn tracking_track(cx: &mut EditContext, input: TrackInputCmd) -> Result<TrackResult> {
    if !input.min_confidence.is_finite() || !(0.0..=1.0).contains(&input.min_confidence) {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            "/min_confidence",
            "min_confidence must be finite and in 0.0..=1.0",
        ));
    }
    if input.end < input.start {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            "/end",
            format!(
                "end frame {} must be >= start frame {}",
                input.end, input.start
            ),
        ));
    }
    let clip_snapshot = require_clip(cx.scene(), "/clip", &input.clip)?.clone();
    let frame_count = clip_snapshot.source.frame_count();
    if input.end >= frame_count {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            "/end",
            format!(
                "end frame {} is outside clip range 0..{frame_count}",
                input.end
            ),
        ));
    }

    let selected_ids: Vec<String> = if input.tracks.trim() == "all" {
        clip_snapshot.tracks.keys().cloned().collect()
    } else {
        let mut ids = Vec::new();
        for raw in input.tracks.split(',') {
            let id = raw.trim();
            if id.is_empty() {
                continue;
            }
            if !clip_snapshot.tracks.contains_key(id) {
                return Err(Error::new(
                    Code::TrackingInvalidParameter,
                    "/tracks",
                    format!(
                        "track {} does not exist in clip {}",
                        quoted(id),
                        quoted(&input.clip)
                    ),
                ));
            }
            ids.push(id.to_owned());
        }
        ids
    };

    if selected_ids.is_empty() || input.start == input.end {
        return Ok(TrackResult {
            clip: input.clip,
            start: input.start,
            end: input.end,
            tracked: selected_ids.len(),
            lost: 0,
            tracks: selected_ids
                .into_iter()
                .filter_map(|id| clip_snapshot.tracks.get(&id).cloned().map(|t| (id, t)))
                .collect(),
        });
    }

    // Build pyramid for starting template frame.
    let start_gray = load_clip_frame(&clip_snapshot.source, input.start, &|id| {
        cx.asset(id).map(|arc| arc.to_vec())
    })?;
    let template_pyr = Pyramid::build(&start_gray);

    // State per selected track: (template_pos, last_pos, prev_vel, alive).
    struct TrackState {
        t_pos: [f64; 2],
        last_pos: [f64; 2],
        vel: [f64; 2],
        last_frame: u64,
        alive: bool,
    }
    let mut updated_tracks = clip_snapshot.tracks.clone();
    let mut states: BTreeMap<String, TrackState> = BTreeMap::new();
    for tid in &selected_ids {
        if let Some(tr) = updated_tracks.get_mut(tid) {
            if let Some(obs0) = tr.observations.iter().find(|o| o.frame == input.start) {
                tr.status = TrackStatus::Active;
                tr.end_frame = None;
                states.insert(
                    tid.clone(),
                    TrackState {
                        t_pos: [obs0.x, obs0.y],
                        last_pos: [obs0.x, obs0.y],
                        vel: [0.0, 0.0],
                        last_frame: input.start,
                        alive: true,
                    },
                );
            }
        }
    }

    for frame in (input.start + 1)..=input.end {
        if !states.values().any(|s| s.alive) {
            break;
        }
        let target_gray = load_clip_frame(&clip_snapshot.source, frame, &|id| {
            cx.asset(id).map(|arc| arc.to_vec())
        })?;
        let target_pyr = Pyramid::build(&target_gray);

        for (tid, st) in &mut states {
            if !st.alive {
                continue;
            }
            let guess_x = st.last_pos[0] + st.vel[0];
            let guess_y = st.last_pos[1] + st.vel[1];
            let tr = updated_tracks.entry(tid.clone()).or_default();
            match track_point_pyramid(
                &template_pyr,
                st.t_pos[0],
                st.t_pos[1],
                &target_pyr,
                guess_x,
                guess_y,
            ) {
                Some(res) if res.confidence >= input.min_confidence => {
                    let nx = canon_f64(res.x);
                    let ny = canon_f64(res.y);
                    st.vel = [nx - st.last_pos[0], ny - st.last_pos[1]];
                    st.last_pos = [nx, ny];
                    st.last_frame = frame;
                    tr.last_confidence = Some(canon_f64(res.confidence));
                    tr.observations.retain(|o| o.frame != frame);
                    tr.observations.push(TrackObservation {
                        frame,
                        x: nx,
                        y: ny,
                    });
                    tr.observations.sort_by_key(|o| o.frame);
                }
                Some(res) => {
                    st.alive = false;
                    tr.status = TrackStatus::Lost;
                    tr.end_frame = Some(st.last_frame);
                    tr.last_confidence = Some(canon_f64(res.confidence));
                }
                None => {
                    st.alive = false;
                    tr.status = TrackStatus::Lost;
                    tr.end_frame = Some(st.last_frame);
                }
            }
        }
    }

    let mut lost_count = 0usize;
    let mut out_tracks = BTreeMap::new();
    for tid in &selected_ids {
        if let Some(tr) = updated_tracks.get(tid) {
            if tr.status == TrackStatus::Lost {
                lost_count += 1;
            }
            out_tracks.insert(tid.clone(), tr.clone());
        }
    }

    let clip = cx
        .scene_mut()
        .tracking_clips
        .get_mut(&input.clip)
        .ok_or_else(|| Error::new(Code::TrackingClipNotFound, "/clip", "clip vanished"))?;
    clip.tracks = updated_tracks;

    Ok(TrackResult {
        clip: input.clip,
        start: input.start,
        end: input.end,
        tracked: out_tracks.len(),
        lost: lost_count,
        tracks: out_tracks,
    })
}

// ---- tracking.solve ----

fn default_seed() -> u64 {
    1
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SolveInput {
    /// Existing tracking clip ID.
    clip: String,
    /// Camera focal length in millimetres (finite, `> 0.0`).
    focal_length_mm: f64,
    /// Horizontal sensor width in millimetres (finite, `> 0.0`).
    sensor_width_mm: f64,
    /// Optional single radial distortion coefficient `k1` (default `0.0`).
    #[serde(default)]
    k1: f64,
    /// Explicit deterministic seed (default `1`).
    #[serde(default = "default_seed")]
    seed: u64,
}

fn tracking_solve(cx: &mut EditContext, input: SolveInput) -> Result<CameraSolution> {
    let clip = require_clip(cx.scene(), "/clip", &input.clip)?;
    let sol = solve_camera(
        &clip.tracks,
        clip.source.width(),
        clip.source.height(),
        input.focal_length_mm,
        input.sensor_width_mm,
        input.k1,
        input.seed,
    )?;
    if sol.mean_reprojection_error_px > HIGH_REPROJECTION_WARNING_PX {
        cx.warn(OpWarning {
            code: Code::TrackingHighReprojectionError,
            message: format!(
                "mean inlier reprojection error {:.3} px exceeds {HIGH_REPROJECTION_WARNING_PX:.1} px",
                sol.mean_reprojection_error_px
            ),
            path: "/clip".into(),
        });
    }
    if let Some(clip_mut) = cx.scene_mut().tracking_clips.get_mut(&input.clip) {
        clip_mut.solution = Some(sol.clone());
    }
    Ok(sol)
}

// ---- tracking.apply ----

fn default_distance_m() -> f64 {
    1.0
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ApplyInput {
    /// Existing solved tracking clip ID.
    clip: String,
    /// Target sequence ID to write the camera animation binding and cut onto.
    sequence: String,
    /// Camera entity ID to create or update.
    camera: String,
    /// Optional track ID whose solved 3D point becomes world origin `[0, 0, 0]`.
    #[serde(default)]
    origin_track: Option<String>,
    /// Optional pair of track IDs (`"t1,t2"`) scaled so their 3D distance equals `distance_m`.
    #[serde(default)]
    scale_tracks: Option<String>,
    /// Physical distance in metres (default `1.0`).
    #[serde(default = "default_distance_m")]
    distance_m: f64,
}

#[derive(Serialize, JsonSchema)]
struct ApplyResult {
    clip: String,
    sequence: String,
    camera: String,
    action: String,
    scale: f64,
    origin: [f64; 3],
    vertical_fov_degrees: f64,
    frames: usize,
}

fn tracking_apply(cx: &mut EditContext, input: ApplyInput) -> Result<ApplyResult> {
    if check_new_id("/camera", &input.camera).is_err() {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            "/camera",
            format!("invalid camera entity ID {}", quoted(&input.camera)),
        ));
    }
    if !input.distance_m.is_finite() || input.distance_m <= 0.0 {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            "/distance_m",
            "distance_m must be finite and > 0.0",
        ));
    }

    let scene = cx.scene();
    let clip = require_clip(scene, "/clip", &input.clip)?;
    let sol = clip.solution.as_ref().ok_or_else(|| {
        Error::new(
            Code::TrackingNotSolved,
            "/clip",
            format!("tracking clip {} has not been solved", quoted(&input.clip)),
        )
        .hint("run tracking.solve first")
    })?;
    if sol.frames.is_empty() {
        return Err(Error::new(
            Code::TrackingNotSolved,
            "/clip",
            "camera solution contains zero frames",
        ));
    }
    let seq = scene.sequences.get(&input.sequence).ok_or_else(|| {
        Error::new(
            Code::SequenceNotFound,
            "/sequence",
            format!("sequence {} does not exist", quoted(&input.sequence)),
        )
        .hint("create it with sequence.create")
    })?;
    let fps_num = seq.fps_num;
    let fps_den = seq.fps_den;

    let origin = if let Some(ref oid) = input.origin_track {
        sol.points
            .get(oid)
            .ok_or_else(|| {
                Error::new(
                    Code::TrackingInvalidParameter,
                    "/origin_track",
                    format!("solved 3D point {} does not exist", quoted(oid)),
                )
            })?
            .position
    } else {
        [0.0, 0.0, 0.0]
    };

    let scale = if let Some(ref pair_str) = input.scale_tracks {
        let parts: Vec<&str> = pair_str
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if parts.len() != 2 {
            return Err(Error::new(
                Code::TrackingInvalidParameter,
                "/scale_tracks",
                "scale_tracks must specify exactly two comma-separated track IDs (e.g. \"t1,t2\")",
            ));
        }
        let p1 = sol
            .points
            .get(parts[0])
            .ok_or_else(|| {
                Error::new(
                    Code::TrackingInvalidParameter,
                    "/scale_tracks",
                    format!("solved 3D point {} does not exist", quoted(parts[0])),
                )
            })?
            .position;
        let p2 = sol
            .points
            .get(parts[1])
            .ok_or_else(|| {
                Error::new(
                    Code::TrackingInvalidParameter,
                    "/scale_tracks",
                    format!("solved 3D point {} does not exist", quoted(parts[1])),
                )
            })?
            .position;
        let dx = p2[0] - p1[0];
        let dy = p2[1] - p1[1];
        let dz = p2[2] - p1[2];
        let dist = libm::sqrt(dx * dx + dy * dy + dz * dz);
        if dist < 1e-12 || !dist.is_finite() {
            return Err(Error::new(
                Code::TrackingInvalidParameter,
                "/scale_tracks",
                "scale tracks occupy the same 3D position",
            ));
        }
        input.distance_m / dist
    } else {
        input.distance_m
    };

    if !scale.is_finite() || scale <= 0.0 {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            "/distance_m",
            format!("computed camera scale {scale} is not finite and positive"),
        ));
    }

    let fov_y_deg = 2.0 * libm::atan2(f64::from(clip.source.height()) * 0.5, sol.fy) * (180.0 / PI);
    if !fov_y_deg.is_finite() || fov_y_deg <= 0.0 || fov_y_deg >= 180.0 {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            "/clip",
            format!("solved vertical FOV {fov_y_deg} degrees must lie strictly inside (0, 180)"),
        ));
    }
    let raw_action_id = format!("track_{}_{}", input.clip, input.camera);
    let action_id = if raw_action_id.len() <= 128 && check_new_id("/camera", &raw_action_id).is_ok()
    {
        raw_action_id
    } else {
        let mut hasher = Sha256::new();
        hasher.update(input.clip.as_bytes());
        hasher.update(b"\0");
        hasher.update(input.camera.as_bytes());
        let digest = hasher.finalize();
        format!(
            "track_{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7]
        )
    };
    let mut channels: BTreeMap<String, Channel> = BTreeMap::new();
    let mut t_keys: [Vec<Keyframe>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut q_keys: [Vec<Keyframe>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];

    let mut prev_q: Option<[f64; 4]> = None;
    let mut first_pos = [0.0; 3];
    let mut first_q = [0.0, 0.0, 0.0, 1.0];
    let mut end_time = 0.0;

    for (idx, fr) in sol.frames.iter().enumerate() {
        let time = rational_seconds(fr.frame, fps_num, fps_den);
        if time > end_time {
            end_time = time;
        }
        let pos = [
            canon_f64((fr.position[0] - origin[0]) * scale),
            canon_f64((fr.position[1] - origin[1]) * scale),
            canon_f64((fr.position[2] - origin[2]) * scale),
        ];
        if !pos.iter().all(|v| v.is_finite()) {
            return Err(Error::new(
                Code::TrackingInvalidParameter,
                "/distance_m",
                format!(
                    "scaled camera position at frame {} overflowed to a non-finite value",
                    fr.frame
                ),
            ));
        }
        // Sign-align consecutive quaternions for smooth linear interpolation.
        let mut q = fr.rotation;
        if let Some(pq) = prev_q {
            let dot = pq[0] * q[0] + pq[1] * q[1] + pq[2] * q[2] + pq[3] * q[3];
            if dot < 0.0 {
                q = [-q[0], -q[1], -q[2], -q[3]];
            }
        }
        prev_q = Some(q);
        if idx == 0 {
            first_pos = pos;
            first_q = q;
        }
        for axis in 0..3 {
            t_keys[axis].push(Keyframe {
                time,
                value: pos[axis],
                interpolation: Interpolation::Linear,
                in_tangent: None,
                out_tangent: None,
            });
        }
        for comp in 0..4 {
            q_keys[comp].push(Keyframe {
                time,
                value: canon_f64(q[comp]),
                interpolation: Interpolation::Linear,
                in_tangent: None,
                out_tangent: None,
            });
        }
    }

    for (axis, keys) in t_keys.into_iter().enumerate() {
        channels.insert(
            format!("/entities/{}/translation/{axis}", input.camera),
            Channel {
                extrapolation: Extrapolation::Hold,
                keys,
            },
        );
    }
    for (comp, keys) in q_keys.into_iter().enumerate() {
        channels.insert(
            format!("/entities/{}/rotation/{comp}", input.camera),
            Channel {
                extrapolation: Extrapolation::Hold,
                keys,
            },
        );
    }

    let action_fps = (fps_num as f64 / fps_den as f64).clamp(1.0, 240.0);
    let focal_mm = sol.focal_length_mm;
    let sensor_w = sol.sensor_width_mm;
    let frames_written = sol.frames.len();

    let scene_mut = cx.scene_mut();
    if let Some(existing) = scene_mut.entities.get_mut(&input.camera) {
        match &mut existing.content {
            EntityKind::Camera {
                vertical_fov_degrees,
                ..
            } => {
                *vertical_fov_degrees = fov_y_deg;
                existing.transform.translation = first_pos;
                existing.transform.rotation = TransformRotation::Quaternion(first_q);
            }
            _ => {
                return Err(Error::new(
                    Code::TrackingInvalidParameter,
                    "/camera",
                    format!(
                        "entity {} already exists and is not a camera",
                        quoted(&input.camera)
                    ),
                ));
            }
        }
    } else {
        scene_mut.entities.insert(
            input.camera.clone(),
            Entity {
                name: input.camera.clone(),
                parent: None,
                transform: Transform {
                    translation: first_pos,
                    rotation: TransformRotation::Quaternion(first_q),
                    ..Transform::default()
                },
                content: EntityKind::Camera {
                    vertical_fov_degrees: fov_y_deg,
                    near: 0.05,
                    far: 1000.0,
                },
            },
        );
    }
    scene_mut.camera_lens.insert(
        input.camera.clone(),
        CameraLens {
            focal_mm,
            sensor_width_mm: sensor_w,
            focus_m: (focal_mm / 1000.0 + 1.0).max(1.0),
            ..CameraLens::default()
        },
    );
    scene_mut.actions.insert(
        action_id.clone(),
        Action {
            fps: action_fps,
            start: 0.0,
            end: end_time,
            loop_playback: false,
            channels,
            events: Vec::new(),
        },
    );
    if let Some(seq_mut) = scene_mut.sequences.get_mut(&input.sequence) {
        seq_mut.action_bindings.retain(|b| b.action != action_id);
        seq_mut.action_bindings.push(ActionBinding {
            action: action_id.clone(),
            at: 0,
            target: None,
        });
        seq_mut.action_bindings.sort_by(|a, b| {
            a.at.cmp(&b.at)
                .then_with(|| a.action.cmp(&b.action))
                .then_with(|| a.target.cmp(&b.target))
        });
        if seq_mut.cuts.is_empty() {
            seq_mut.cuts.push(CameraCut {
                frame: 0,
                camera: input.camera.clone(),
            });
        }
    }

    Ok(ApplyResult {
        clip: input.clip,
        sequence: input.sequence,
        camera: input.camera,
        action: action_id,
        scale: canon_f64(scale),
        origin,
        vertical_fov_degrees: canon_f64(fov_y_deg),
        frames: frames_written,
    })
}
