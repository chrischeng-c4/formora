//! 2D layered vector stroke drawings and frame-by-frame keyframes.
//! See `docs/drawing.md`.
use crate::error::{Code, Error, quoted};
use crate::operation;
use crate::scene::{self, Scene, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum canvas width or height in pixels.
pub const MAX_DRAWING_DIM: u32 = 8192;
/// Maximum number of points allowed in a single stroke.
pub const MAX_POINTS_PER_STROKE: usize = 100_000;
/// Maximum total number of points allowed across all layers and keyframes in one drawing.
pub const MAX_POINTS_PER_DRAWING: usize = 1_000_000;
/// Maximum smoothing iterations per edit call.
pub const MAX_SMOOTH_ITERATIONS: u32 = 100;
/// Maximum intermediate frames generated in a single `drawing.interpolate` call.
pub const MAX_INTERPOLATE_FRAMES: u64 = 10_000;
/// Maximum frames rendered in a single `drawing.render` call (inclusive span).
pub const MAX_RENDER_FRAMES: u64 = 10_000;
/// Maximum onion-skin ghost frames before or after the current frame.
pub const MAX_ONION_FRAMES: u64 = 32;

const fn default_one() -> f64 {
    1.0
}

const fn default_true() -> bool {
    true
}

const fn default_next_stroke_id() -> u64 {
    1
}

/// A single 2D canvas stroke point in pixels (`(0, 0)` top-left, `+Y` downward).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StrokePoint {
    /// Horizontal position in pixels from the left edge.
    pub x: f64,
    /// Vertical position in pixels from the top edge (`+Y` downward).
    pub y: f64,
    /// Normalized stylus pressure in `0.0..=1.0`; local width is `stroke.width * pressure`.
    #[serde(default = "default_one")]
    pub pressure: f64,
}

/// A 2D vector stroke belonging to a layer keyframe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Stroke {
    /// Unique stroke ID within the drawing (`1..=128` of `A-Z a-z 0-9 _ -`).
    pub id: String,
    /// Ordered polyline vertices (`1..=100_000`).
    pub points: Vec<StrokePoint>,
    /// Base stroke width in pixels (`>= 0.0`); local width at a point is `width * pressure`.
    pub width: f64,
    /// Straight RGBA stroke color in `0.0..=1.0`.
    pub color: [f64; 4],
    /// Optional straight RGBA fill color in `0.0..=1.0`, applied when `closed` is `true` using even-odd rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<[f64; 4]>,
    /// Whether the polyline closes back to its first point.
    #[serde(default)]
    pub closed: bool,
}

/// One ordered drawing layer holding sparse frame-by-frame keyframes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DrawingLayer {
    /// Unique layer name within the drawing (`1..=128` of `A-Z a-z 0-9 _ -`).
    pub name: String,
    /// Layer opacity multiplier in `0.0..=1.0`.
    #[serde(default = "default_one")]
    pub opacity: f64,
    /// Whether this layer participates in `drawing.query` and `drawing.render`.
    #[serde(default = "default_true")]
    pub visible: bool,
    /// Sparse keyframes keyed by zero-based frame number; each keyframe holds until the next.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keyframes: BTreeMap<u64, Vec<Stroke>>,
}

/// One 2D drawing canvas stored in `Scene::drawings`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DrawingDoc {
    /// Canvas width in pixels (`1..=8192`).
    pub width: u32,
    /// Canvas height in pixels (`1..=8192`).
    pub height: u32,
    /// Ordered layers rendered bottom-to-top.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<DrawingLayer>,
    /// Monotonic counter used to assign deterministic stroke IDs (`s1`, `s2`, ...).
    #[serde(default = "default_next_stroke_id")]
    pub next_stroke_id: u64,
}

impl DrawingDoc {
    /// Returns the total number of points stored across all layers and keyframes (saturating on overflow).
    pub fn total_points(&self) -> usize {
        self.layers
            .iter()
            .flat_map(|layer| layer.keyframes.values())
            .flat_map(|strokes| strokes.iter())
            .fold(0usize, |acc, s| acc.saturating_add(s.points.len()))
    }

    /// Collects all existing stroke IDs across all layers and keyframes.
    pub fn stroke_ids(&self) -> BTreeSet<String> {
        let mut ids = BTreeSet::new();
        for layer in &self.layers {
            for strokes in layer.keyframes.values() {
                for stroke in strokes {
                    ids.insert(stroke.id.clone());
                }
            }
        }
        ids
    }

    /// Allocates the next deterministic unused stroke ID (`s1`, `s2`, ...) advancing `*next_id`.
    /// Returns `drawing.limit_exceeded` if the `u64` ID counter is exhausted without finding a free ID.
    pub fn allocate_stroke_id(
        next_id: &mut u64,
        used: &mut BTreeSet<String>,
    ) -> operation::Result<String> {
        if *next_id == 0 {
            *next_id = 1;
        }
        loop {
            let current = *next_id;
            let candidate = format!("s{current}");
            if used.insert(candidate.clone()) {
                *next_id = current.checked_add(1).unwrap_or(u64::MAX);
                return Ok(candidate);
            }
            let Some(next) = current.checked_add(1) else {
                return Err(Error::new(
                    Code::DrawingLimitExceeded,
                    "/strokes",
                    "stroke ID counter exhausted at u64::MAX",
                )
                .hint("pass explicit unused stroke IDs or create a new drawing"));
            };
            *next_id = next;
        }
    }

    /// Returns the active strokes held at `frame` for `layer`, or an empty slice if none exists at or before `frame`.
    pub fn active_layer_strokes(layer: &DrawingLayer, frame: u64) -> &[Stroke] {
        layer
            .keyframes
            .range(..=frame)
            .next_back()
            .map_or(&[], |(_, strokes)| strokes.as_slice())
    }
}

/// Validates canvas dimensions (`1..=MAX_DRAWING_DIM`).
pub fn validate_dimensions(width: u32, height: u32) -> operation::Result<()> {
    if width == 0 || width > MAX_DRAWING_DIM {
        return Err(Error::new(
            Code::InputInvalid,
            "/width",
            format!("drawing width must be between 1 and {MAX_DRAWING_DIM}, got {width}"),
        )
        .hint("choose a canvas width in 1..=8192"));
    }
    if height == 0 || height > MAX_DRAWING_DIM {
        return Err(Error::new(
            Code::InputInvalid,
            "/height",
            format!("drawing height must be between 1 and {MAX_DRAWING_DIM}, got {height}"),
        )
        .hint("choose a canvas height in 1..=8192"));
    }
    Ok(())
}

/// Validates layer opacity (`finite` and in `0.0..=1.0`).
pub fn validate_opacity(opacity: f64, path: &str) -> operation::Result<()> {
    if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
        return Err(Error::new(
            Code::InputInvalid,
            path,
            format!("layer opacity must be finite and in 0.0..=1.0, got {opacity}"),
        )
        .hint("choose an opacity between 0.0 and 1.0"));
    }
    Ok(())
}

/// Validates an RGBA color (`finite` and each channel in `0.0..=1.0`).
pub fn validate_color(color: [f64; 4], path: &str) -> operation::Result<()> {
    for (i, ch) in color.iter().enumerate() {
        if !ch.is_finite() || !(0.0..=1.0).contains(ch) {
            return Err(Error::new(
                Code::DrawingInvalidPoint,
                format!("{path}/{i}"),
                format!("color channel {i} must be finite and in 0.0..=1.0, got {ch}"),
            )
            .hint("use straight RGBA channel values between 0.0 and 1.0"));
        }
    }
    Ok(())
}

/// Validates one stroke point (`x`, `y` finite; `pressure` finite and in `0.0..=1.0`).
pub fn validate_point(pt: &StrokePoint, path: &str) -> operation::Result<()> {
    if !pt.x.is_finite() {
        return Err(Error::new(
            Code::DrawingInvalidPoint,
            format!("{path}/x"),
            format!("point x must be finite, got {}", pt.x),
        )
        .hint("provide finite pixel coordinates"));
    }
    if !pt.y.is_finite() {
        return Err(Error::new(
            Code::DrawingInvalidPoint,
            format!("{path}/y"),
            format!("point y must be finite, got {}", pt.y),
        )
        .hint("provide finite pixel coordinates"));
    }
    if !pt.pressure.is_finite() || !(0.0..=1.0).contains(&pt.pressure) {
        return Err(Error::new(
            Code::DrawingInvalidPoint,
            format!("{path}/pressure"),
            format!(
                "point pressure must be finite and in 0.0..=1.0, got {}",
                pt.pressure
            ),
        )
        .hint("provide a pressure value between 0.0 and 1.0"));
    }
    Ok(())
}

/// Validates a stroke's geometry, width, colors, and per-stroke point count limit.
pub fn validate_stroke(stroke: &Stroke, path: &str) -> operation::Result<()> {
    if stroke.points.is_empty() {
        return Err(Error::new(
            Code::DrawingInvalidPoint,
            format!("{path}/points"),
            "stroke must contain at least 1 point",
        )
        .hint("provide one or more [x, y] points"));
    }
    if stroke.points.len() > MAX_POINTS_PER_STROKE {
        return Err(Error::new(
            Code::DrawingLimitExceeded,
            format!("{path}/points"),
            format!(
                "stroke {} has {} points, exceeding limit of {MAX_POINTS_PER_STROKE}",
                quoted(&stroke.id),
                stroke.points.len()
            ),
        )
        .hint("split or simplify the stroke to at most 100000 points"));
    }
    if !stroke.width.is_finite() || stroke.width < 0.0 {
        return Err(Error::new(
            Code::DrawingInvalidPoint,
            format!("{path}/width"),
            format!(
                "stroke width must be finite and >= 0.0, got {}",
                stroke.width
            ),
        )
        .hint("use a non-negative finite pixel width"));
    }
    validate_color(stroke.color, &format!("{path}/color"))?;
    if let Some(fill) = stroke.fill {
        validate_color(fill, &format!("{path}/fill"))?;
    }
    for (i, pt) in stroke.points.iter().enumerate() {
        validate_point(pt, &format!("{path}/points/{i}"))?;
    }
    Ok(())
}

/// Validates a single drawing document entry in `scene.drawings`.
pub(crate) fn validate_entry(id: &str, doc: &DrawingDoc) -> scene::Result<()> {
    if !valid_id(id) {
        return fail(format!("invalid drawing ID: {id}"));
    }
    validate_dimensions(doc.width, doc.height)?;
    let mut layer_names = BTreeSet::new();
    let mut stroke_ids = BTreeSet::new();
    let mut total_points: usize = 0;

    for (li, layer) in doc.layers.iter().enumerate() {
        if !valid_id(&layer.name) {
            return fail(format!("drawing {id}: invalid layer name {}", layer.name));
        }
        if !layer_names.insert(layer.name.as_str()) {
            return fail(format!("drawing {id}: duplicate layer name {}", layer.name));
        }
        validate_opacity(layer.opacity, &format!("/layers/{li}/opacity"))?;
        for (frame, strokes) in &layer.keyframes {
            for (si, stroke) in strokes.iter().enumerate() {
                if !valid_id(&stroke.id) {
                    return fail(format!(
                        "drawing {id}: invalid stroke ID {} on layer {} frame {frame}",
                        stroke.id, layer.name
                    ));
                }
                if !stroke_ids.insert(stroke.id.as_str()) {
                    return fail(format!(
                        "drawing {id}: duplicate stroke ID {}",
                        quoted(&stroke.id)
                    ));
                }
                validate_stroke(stroke, &format!("/layers/{li}/keyframes/{frame}/{si}"))?;
                total_points = total_points
                    .checked_add(stroke.points.len())
                    .ok_or_else(|| {
                        Error::new(
                            Code::DrawingLimitExceeded,
                            "/strokes",
                            format!("drawing {id} total point count overflowed"),
                        )
                    })?;
                if total_points > MAX_POINTS_PER_DRAWING {
                    return Err(Error::new(
                        Code::DrawingLimitExceeded,
                        "/strokes",
                        format!(
                            "drawing {id} exceeds maximum total point count of {MAX_POINTS_PER_DRAWING}"
                        ),
                    )
                    .into());
                }
            }
        }
    }
    Ok(())
}

/// Validates all drawings on `scene`.
pub(crate) fn validate(scene: &Scene) -> scene::Result<()> {
    for (id, doc) in &scene.drawings {
        validate_entry(id, doc)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_stroke() -> Stroke {
        Stroke {
            id: "s1".into(),
            points: vec![
                StrokePoint {
                    x: 10.0,
                    y: 20.0,
                    pressure: 1.0,
                },
                StrokePoint {
                    x: 30.0,
                    y: 40.0,
                    pressure: 0.5,
                },
            ],
            width: 4.0,
            color: [0.0, 0.0, 0.0, 1.0],
            fill: None,
            closed: false,
        }
    }

    #[test]
    fn rejects_nan_and_inf_points_and_attributes() {
        let mut s = ok_stroke();
        s.points[0].x = f64::NAN;
        assert_eq!(
            validate_stroke(&s, "/s").unwrap_err().code,
            Code::DrawingInvalidPoint
        );

        let mut s = ok_stroke();
        s.points[0].y = f64::INFINITY;
        assert_eq!(
            validate_stroke(&s, "/s").unwrap_err().code,
            Code::DrawingInvalidPoint
        );

        let mut s = ok_stroke();
        s.points[0].pressure = f64::NAN;
        assert_eq!(
            validate_stroke(&s, "/s").unwrap_err().code,
            Code::DrawingInvalidPoint
        );

        let mut s = ok_stroke();
        s.points[0].pressure = 1.2;
        assert_eq!(
            validate_stroke(&s, "/s").unwrap_err().code,
            Code::DrawingInvalidPoint
        );

        let mut s = ok_stroke();
        s.width = f64::NAN;
        assert_eq!(
            validate_stroke(&s, "/s").unwrap_err().code,
            Code::DrawingInvalidPoint
        );

        let mut s = ok_stroke();
        s.color[0] = f64::NEG_INFINITY;
        assert_eq!(
            validate_stroke(&s, "/s").unwrap_err().code,
            Code::DrawingInvalidPoint
        );

        let mut s = ok_stroke();
        s.fill = Some([0.0, 1.0, 0.0, f64::NAN]);
        assert_eq!(
            validate_stroke(&s, "/s").unwrap_err().code,
            Code::DrawingInvalidPoint
        );
    }

    #[test]
    fn rejects_per_stroke_limit_exceeded() {
        let s = Stroke {
            id: "big".into(),
            points: vec![
                StrokePoint {
                    x: 0.0,
                    y: 0.0,
                    pressure: 1.0
                };
                MAX_POINTS_PER_STROKE + 1
            ],
            width: 1.0,
            color: [0.0, 0.0, 0.0, 1.0],
            fill: None,
            closed: false,
        };
        assert_eq!(
            validate_stroke(&s, "/s").unwrap_err().code,
            Code::DrawingLimitExceeded
        );
    }

    #[test]
    fn allocate_stroke_id_returns_limit_exceeded_when_exhausted() {
        let mut next_id = u64::MAX;
        let mut used = BTreeSet::new();
        used.insert(format!("s{}", u64::MAX));
        assert_eq!(
            DrawingDoc::allocate_stroke_id(&mut next_id, &mut used)
                .unwrap_err()
                .code,
            Code::DrawingLimitExceeded
        );
    }

    #[test]
    fn active_layer_strokes_holds_previous_keyframe() {
        let mut keyframes = BTreeMap::new();
        keyframes.insert(0, vec![ok_stroke()]);
        keyframes.insert(12, Vec::new());
        let layer = DrawingLayer {
            name: "ink".into(),
            opacity: 1.0,
            visible: true,
            keyframes,
        };
        assert_eq!(DrawingDoc::active_layer_strokes(&layer, 0).len(), 1);
        assert_eq!(DrawingDoc::active_layer_strokes(&layer, 11).len(), 1);
        assert_eq!(DrawingDoc::active_layer_strokes(&layer, 12).len(), 0);
    }
}
