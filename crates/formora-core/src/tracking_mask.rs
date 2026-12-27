//! Scene document types and validation for camera tracking clips and spline masks.
//! See `docs/tracking-masks.md`.
use crate::error::{Code, Error};
use crate::project::AssetId;
use crate::scene::{self, Scene, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Maximum image/mask dimension in pixels.
pub const MAX_MEDIA_DIM: u32 = 8192;
/// Maximum number of frames permitted in a `frame_dir` tracking clip.
pub const MAX_TRACKING_FRAMES: usize = 100_000;
/// Maximum number of feature tracks permitted in one tracking clip.
pub const MAX_TRACKS_PER_CLIP: usize = 4096;
/// Maximum number of 2D observations permitted in one feature track.
pub const MAX_OBSERVATIONS_PER_TRACK: usize = 100_000;
/// Maximum Gaussian feather radius for spline masks in pixels.
pub const MAX_MASK_FEATHER: f64 = 500.0;
/// Maximum corners returned by a single `tracking.detect` call.
pub const MAX_DETECT_CORNERS: usize = 10_000;
/// Minimum number of valid tracks (>= 2 frames) required by `tracking.solve`.
pub const MIN_SOLVE_TRACKS: usize = 8;
/// Mean inlier reprojection error threshold (pixels) above which a warning is emitted.
pub const HIGH_REPROJECTION_WARNING_PX: f64 = 2.0;

/// Canonicalize `-0.0` to `0.0` for byte-identical JSON output.
#[inline]
pub fn canon_f64(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Image container format for a frame directory clip entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FrameImageFormat {
    Png,
    Exr,
}

/// Content-addressed frame reference inside a `frame_dir` tracking clip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FrameAssetRef {
    /// Zero-based frame index.
    pub frame: u64,
    /// Hex SHA-256 content hash stored under `assets/<sha256>`.
    pub asset: String,
    /// Decoded image format (`png` or `exr`).
    pub format: FrameImageFormat,
}

/// Source media description for a [`TrackingClipDoc`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClipSource {
    /// Content-addressed RIFF `AVI ` video stored under `assets/<sha256>`.
    Avi {
        asset: String,
        width: u32,
        height: u32,
        frame_count: u64,
        fps_num: u64,
        fps_den: u64,
    },
    /// Sorted content-addressed PNG/EXR frames stored under `assets/<sha256>`.
    FrameDir {
        width: u32,
        height: u32,
        fps_num: u64,
        fps_den: u64,
        frames: Vec<FrameAssetRef>,
    },
}

impl ClipSource {
    pub fn width(&self) -> u32 {
        match self {
            Self::Avi { width, .. } | Self::FrameDir { width, .. } => *width,
        }
    }

    pub fn height(&self) -> u32 {
        match self {
            Self::Avi { height, .. } | Self::FrameDir { height, .. } => *height,
        }
    }

    pub fn frame_count(&self) -> u64 {
        match self {
            Self::Avi { frame_count, .. } => *frame_count,
            Self::FrameDir { frames, .. } => frames.len() as u64,
        }
    }

    pub fn fps_num(&self) -> u64 {
        match self {
            Self::Avi { fps_num, .. } | Self::FrameDir { fps_num, .. } => *fps_num,
        }
    }

    pub fn fps_den(&self) -> u64 {
        match self {
            Self::Avi { fps_den, .. } | Self::FrameDir { fps_den, .. } => *fps_den,
        }
    }
}

/// Lifecycle status of a 2D feature track.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrackStatus {
    #[default]
    Active,
    Lost,
    Manual,
}

/// One 2D pixel observation of a feature track at frame `frame`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackObservation {
    /// Zero-based integer frame index.
    pub frame: u64,
    /// Horizontal pixel coordinate from top-left origin.
    pub x: f64,
    /// Vertical pixel coordinate from top-left origin (downward positive).
    pub y: f64,
}

/// One named 2D feature track inside a [`TrackingClipDoc`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Track2D {
    /// Observations sorted strictly ascending by `frame`.
    #[serde(default)]
    pub observations: Vec<TrackObservation>,
    /// Current tracking status (`active`, `lost`, or `manual`).
    #[serde(default)]
    pub status: TrackStatus,
    /// Last valid frame index where the track stopped (set when `status == lost`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_frame: Option<u64>,
    /// Last measured ZNCC confidence score in `[-1.0, 1.0]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_confidence: Option<f64>,
}

/// Solved camera pose for a single frame in right-handed Z-up world space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SolvedCameraFrame {
    /// Zero-based integer frame index.
    pub frame: u64,
    /// Camera center position `[x, y, z]` in world coordinates.
    pub position: [f64; 3],
    /// Unit quaternion `[x, y, z, w]` rotating camera-local vectors to world coordinates (`-Z` forward, `+Y` up).
    pub rotation: [f64; 4],
    /// Mean inlier reprojection error in pixels on this frame.
    pub reprojection_error_px: f64,
}

/// Solved 3D world point corresponding to one track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SolvedPoint3D {
    /// Reconstructed 3D world position `[x, y, z]`.
    pub position: [f64; 3],
    /// Whether this track was classified as a static-scene inlier.
    pub inlier: bool,
    /// Mean reprojection error across observed solved frames in pixels.
    pub reprojection_error_px: f64,
}

/// Stored camera motion solve output on a [`TrackingClipDoc`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CameraSolution {
    pub focal_length_mm: f64,
    pub sensor_width_mm: f64,
    pub fx: f64,
    pub fy: f64,
    pub cx: f64,
    pub cy: f64,
    pub k1: f64,
    pub seed: u64,
    pub mean_reprojection_error_px: f64,
    pub max_reprojection_error_px: f64,
    pub inlier_tracks: usize,
    pub outlier_tracks: usize,
    pub frames: Vec<SolvedCameraFrame>,
    pub points: BTreeMap<String, SolvedPoint3D>,
}

/// Complete tracking clip record stored in `Scene::tracking_clips`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackingClipDoc {
    pub source: ClipSource,
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub tracks: BTreeMap<String, Track2D>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solution: Option<CameraSolution>,
}

// ---- Spline Masks ----

/// Boolean combination mode for a spline layer within a [`SplineMaskDoc`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MaskMode {
    #[default]
    Add,
    Subtract,
}

fn default_zero_pair() -> [f64; 2] {
    [0.0, 0.0]
}

fn default_true() -> bool {
    true
}

/// One cubic Bezier vertex with relative incoming and outgoing handle offsets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MaskVertex {
    /// Anchor position `[x, y]` in pixels from top-left origin.
    pub pos: [f64; 2],
    /// Incoming cubic Bezier control offset `[dx, dy]` relative to `pos`.
    #[serde(default = "default_zero_pair")]
    pub handle_in: [f64; 2],
    /// Outgoing cubic Bezier control offset `[dx, dy]` relative to `pos`.
    #[serde(default = "default_zero_pair")]
    pub handle_out: [f64; 2],
}

/// Keyframed vertex snapshot for a [`MaskSpline`] at frame `frame`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MaskKeyframe {
    /// Zero-based integer frame index.
    pub frame: u64,
    /// Vertices at this frame (must match base spline vertex count).
    pub points: Vec<MaskVertex>,
}

/// One closed cubic Bezier spline inside a [`SplineMaskDoc`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MaskSpline {
    /// Optional spline identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    /// Accumulation mode (`add` or `subtract`, default `add`).
    #[serde(default)]
    pub mode: MaskMode,
    /// Must be `true`; only closed cubic Bezier splines are supported.
    #[serde(default = "default_true")]
    pub closed: bool,
    /// Static/base closed spline control vertices (`>= 3`).
    pub points: Vec<MaskVertex>,
    /// Optional frame keyframes sorted ascending by `frame`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keyframes: Vec<MaskKeyframe>,
}

/// Named keyframable spline mask stored in `Scene::masks`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplineMaskDoc {
    /// Canvas width in pixels (`1..=8192`).
    pub width: u32,
    /// Canvas height in pixels (`1..=8192`).
    pub height: u32,
    /// Gaussian feather radius in pixels (`0.0..=500.0`).
    #[serde(default)]
    pub feather: f64,
    /// Ordered list of closed cubic Bezier splines.
    #[serde(default)]
    pub splines: Vec<MaskSpline>,
}

/// Validates a [`SplineMaskDoc`] and returns a detailed `mask.invalid_parameter` error.
pub fn validate_mask_doc(mask: &SplineMaskDoc, path: &str) -> Result<(), Error> {
    if mask.width == 0 || mask.height == 0 {
        return Err(Error::new(
            Code::MaskInvalidParameter,
            path,
            "mask width and height must both be >= 1",
        ));
    }
    if mask.width > MAX_MEDIA_DIM || mask.height > MAX_MEDIA_DIM {
        return Err(Error::new(
            Code::LimitExceeded,
            path,
            format!(
                "mask dimensions {}x{} exceed maximum {MAX_MEDIA_DIM}x{MAX_MEDIA_DIM}",
                mask.width, mask.height
            ),
        ));
    }
    if !mask.feather.is_finite() || !(0.0..=MAX_MASK_FEATHER).contains(&mask.feather) {
        return Err(Error::new(
            Code::MaskInvalidParameter,
            format!("{path}/feather"),
            format!(
                "feather must be finite and in 0.0..={MAX_MASK_FEATHER}, got {}",
                mask.feather
            ),
        ));
    }
    for (si, spline) in mask.splines.iter().enumerate() {
        let sp = format!("{path}/splines/{si}");
        if !spline.id.is_empty() && !valid_id(&spline.id) {
            return Err(Error::new(
                Code::MaskInvalidParameter,
                format!("{sp}/id"),
                format!("invalid spline ID {:?}", spline.id),
            ));
        }
        if !spline.closed {
            return Err(Error::new(
                Code::MaskInvalidParameter,
                format!("{sp}/closed"),
                "spline masks must be closed (closed: true)",
            ));
        }
        if spline.points.len() < 3 {
            return Err(Error::new(
                Code::MaskInvalidParameter,
                format!("{sp}/points"),
                format!(
                    "closed spline requires at least 3 vertices, got {}",
                    spline.points.len()
                ),
            ));
        }
        validate_vertices(&spline.points, &format!("{sp}/points"))?;
        let expected_len = spline.points.len();
        let mut prev_frame: Option<u64> = None;
        for (ki, kf) in spline.keyframes.iter().enumerate() {
            let kp = format!("{sp}/keyframes/{ki}");
            if let Some(prev) = prev_frame {
                if kf.frame <= prev {
                    return Err(Error::new(
                        Code::MaskInvalidParameter,
                        format!("{kp}/frame"),
                        format!(
                            "spline keyframes must be strictly ascending by frame (got {} after {prev})",
                            kf.frame
                        ),
                    ));
                }
            }
            prev_frame = Some(kf.frame);
            if kf.points.len() != expected_len {
                return Err(Error::new(
                    Code::MaskInvalidParameter,
                    format!("{kp}/points"),
                    format!(
                        "keyframe vertex count {} does not match base count {expected_len}",
                        kf.points.len()
                    ),
                ));
            }
            validate_vertices(&kf.points, &format!("{kp}/points"))?;
        }
    }
    Ok(())
}

fn validate_vertices(points: &[MaskVertex], path: &str) -> Result<(), Error> {
    for (vi, v) in points.iter().enumerate() {
        let vp = format!("{path}/{vi}");
        if !v.pos.iter().all(|c| c.is_finite()) {
            return Err(Error::new(
                Code::MaskInvalidParameter,
                format!("{vp}/pos"),
                "vertex pos must contain finite numbers",
            ));
        }
        if !v.handle_in.iter().all(|c| c.is_finite()) {
            return Err(Error::new(
                Code::MaskInvalidParameter,
                format!("{vp}/handle_in"),
                "vertex handle_in must contain finite numbers",
            ));
        }
        if !v.handle_out.iter().all(|c| c.is_finite()) {
            return Err(Error::new(
                Code::MaskInvalidParameter,
                format!("{vp}/handle_out"),
                "vertex handle_out must contain finite numbers",
            ));
        }
    }
    Ok(())
}

/// Validates a single [`TrackingClipDoc`] entry.
pub(crate) fn validate_clip_entry(id: &str, clip: &TrackingClipDoc) -> scene::Result<()> {
    if !valid_id(id) {
        return fail(format!("invalid tracking clip ID: {id}"));
    }
    let w = clip.source.width();
    let h = clip.source.height();
    if w == 0 || h == 0 || w > MAX_MEDIA_DIM || h > MAX_MEDIA_DIM {
        return fail(format!("tracking clip {id}: invalid dimensions {w}x{h}"));
    }
    if clip.source.frame_count() == 0 {
        return fail(format!(
            "tracking clip {id}: clip must contain at least 1 frame"
        ));
    }
    if clip.source.fps_num() == 0 || clip.source.fps_den() == 0 {
        return fail(format!(
            "tracking clip {id}: fps_num and fps_den must be >= 1"
        ));
    }
    match &clip.source {
        ClipSource::Avi { asset, .. } => {
            if asset.parse::<AssetId>().is_err() {
                return fail(format!(
                    "tracking clip {id}: invalid AVI asset hash {asset}"
                ));
            }
        }
        ClipSource::FrameDir { frames, .. } => {
            if frames.len() > MAX_TRACKING_FRAMES {
                return fail(format!(
                    "tracking clip {id}: frame count {} exceeds maximum {MAX_TRACKING_FRAMES}",
                    frames.len()
                ));
            }
            let mut prev: Option<u64> = None;
            for fref in frames {
                if let Some(p) = prev {
                    if fref.frame <= p {
                        return fail(format!(
                            "tracking clip {id}: frame references must be strictly ascending"
                        ));
                    }
                }
                prev = Some(fref.frame);
                if fref.asset.parse::<AssetId>().is_err() {
                    return fail(format!(
                        "tracking clip {id}: invalid frame asset hash {}",
                        fref.asset
                    ));
                }
            }
        }
    }
    if clip.tracks.len() > MAX_TRACKS_PER_CLIP {
        return fail(format!(
            "tracking clip {id}: track count {} exceeds maximum {MAX_TRACKS_PER_CLIP}",
            clip.tracks.len()
        ));
    }
    for (tid, track) in &clip.tracks {
        if !valid_id(tid) {
            return fail(format!("tracking clip {id}: invalid track ID {tid}"));
        }
        if track.observations.len() > MAX_OBSERVATIONS_PER_TRACK {
            return fail(format!(
                "tracking clip {id}: track {tid} observation count {} exceeds maximum {MAX_OBSERVATIONS_PER_TRACK}",
                track.observations.len()
            ));
        }
        let mut prev: Option<u64> = None;
        for obs in &track.observations {
            if let Some(p) = prev {
                if obs.frame <= p {
                    return fail(format!(
                        "tracking clip {id}: track {tid} observations must be strictly ascending"
                    ));
                }
            }
            prev = Some(obs.frame);
            if !obs.x.is_finite() || !obs.y.is_finite() {
                return fail(format!(
                    "tracking clip {id}: track {tid} observation must be finite"
                ));
            }
        }
        if let Some(c) = track.last_confidence {
            if !c.is_finite() {
                return fail(format!(
                    "tracking clip {id}: track {tid} last_confidence must be finite"
                ));
            }
        }
    }
    if let Some(sol) = &clip.solution {
        if !sol.focal_length_mm.is_finite()
            || sol.focal_length_mm <= 0.0
            || !sol.sensor_width_mm.is_finite()
            || sol.sensor_width_mm <= 0.0
            || !sol.k1.is_finite()
            || !sol.mean_reprojection_error_px.is_finite()
            || !sol.max_reprojection_error_px.is_finite()
        {
            return fail(format!(
                "tracking clip {id}: invalid camera solution parameters"
            ));
        }
        for fr in &sol.frames {
            if !fr.position.iter().all(|v| v.is_finite())
                || !fr.rotation.iter().all(|v| v.is_finite())
                || !fr.reprojection_error_px.is_finite()
            {
                return fail(format!(
                    "tracking clip {id}: invalid solved camera frame {}",
                    fr.frame
                ));
            }
        }
        for (pid, pt) in &sol.points {
            if !pt.position.iter().all(|v| v.is_finite()) || !pt.reprojection_error_px.is_finite() {
                return fail(format!("tracking clip {id}: invalid solved 3D point {pid}"));
            }
        }
    }
    Ok(())
}

/// Validates all tracking clips on `scene`.
pub(crate) fn validate_clips(scene: &Scene) -> scene::Result<()> {
    for (id, clip) in &scene.tracking_clips {
        validate_clip_entry(id, clip)?;
    }
    Ok(())
}

/// Validates all spline masks on `scene`.
pub(crate) fn validate_masks(scene: &Scene) -> scene::Result<()> {
    for (id, mask) in &scene.masks {
        if !valid_id(id) {
            return fail(format!("invalid spline mask ID: {id}"));
        }
        validate_mask_doc(mask, &format!("/masks/{id}"))
            .map_err(|e| scene::SceneError(e.message))?;
    }
    Ok(())
}
