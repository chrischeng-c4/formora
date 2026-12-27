//! Compositor node graph document, node type specifications, and static validation.
//! See `docs/compositor.md`.
use crate::error::{Code, Error, did_you_mean, quoted};
use crate::scene::{self, Scene, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum number of nodes permitted in a single composite graph.
pub const MAX_COMPOSITE_NODES: usize = 256;
/// Maximum image/canvas width or height in pixels.
pub const MAX_COMPOSITE_DIM: u32 = 8192;
/// Maximum `gaussian_blur` radius in pixels.
pub const MAX_BLUR_RADIUS: f64 = 500.0;
/// Maximum absolute `exposure.stops` value.
pub const MAX_EXPOSURE_STOPS: f64 = 32.0;
/// Maximum frames permitted in a single `composite.render` or `composite.validate` range.
pub const MAX_COMPOSITE_FRAMES: u64 = 1_000_000;
/// Maximum zero-padding width permitted in `sequence_input` frame patterns.
pub const MAX_PATTERN_WIDTH: usize = 32;

/// Socket value type exchanged between composite nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SocketType {
    /// Linear-light premultiplied RGBA `f32` image buffer.
    Image,
    /// Single-channel linear `f32` scalar mask.
    Mask,
}

impl SocketType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Mask => "mask",
        }
    }
}

/// Static description of one node input or output socket.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SocketSpec {
    pub name: &'static str,
    #[serde(rename = "type")]
    pub socket_type: SocketType,
    pub required: bool,
}

/// Static description of one node type returned by `composite.node_types`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct NodeTypeSpec {
    #[serde(rename = "type")]
    pub node_type: &'static str,
    pub summary: &'static str,
    pub inputs: Vec<SocketSpec>,
    pub outputs: Vec<SocketSpec>,
    pub params_schema: Value,
}

/// One node inside a [`CompositeGraphDoc`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompositeNode {
    /// Registered node type name (e.g. `image_input`, `alpha_over`, `exposure`, `output`).
    #[serde(rename = "type")]
    pub node_type: String,
    /// Node-specific parameters validated against the node type specification.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, Value>,
}

/// One directed connection from a source output socket to a destination input socket.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompositeLink {
    /// Source node ID.
    pub from_node: String,
    /// Source output socket name.
    pub from_socket: String,
    /// Destination node ID.
    pub to_node: String,
    /// Destination input socket name.
    pub to_socket: String,
}

/// Complete JSON compositor node graph stored in `Scene::composite_graphs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompositeGraphDoc {
    /// Nodes keyed by node ID (`1..=128` of `A-Z a-z 0-9 _ -`).
    pub nodes: BTreeMap<String, CompositeNode>,
    /// Directed socket links between nodes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<CompositeLink>,
}

/// One issue reported by `composite.validate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CompositeIssue {
    pub code: String,
    pub path: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
}

const fn req(name: &'static str, socket_type: SocketType) -> SocketSpec {
    SocketSpec {
        name,
        socket_type,
        required: true,
    }
}

const fn opt(name: &'static str, socket_type: SocketType) -> SocketSpec {
    SocketSpec {
        name,
        socket_type,
        required: false,
    }
}

/// Returns specifications for all supported compositor node types in deterministic order.
pub fn node_type_specs() -> Vec<NodeTypeSpec> {
    vec![
        NodeTypeSpec {
            node_type: "image_input",
            summary: "Load a single PNG (decoded sRGB to linear) or OpenEXR (linear) image file",
            inputs: vec![],
            outputs: vec![req("image", SocketType::Image)],
            params_schema: json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": {"type": "string", "description": "Path to a PNG or EXR file"},
                    "pass": {"type": "string", "default": "color", "description": "Multi-layer EXR pass/layer name"},
                    "colorspace": {"type": "string", "enum": ["auto", "srgb", "linear"], "default": "auto"},
                    "premultiplied": {"type": "boolean", "description": "Defaults to false for PNG and true for EXR"}
                }
            }),
        },
        NodeTypeSpec {
            node_type: "sequence_input",
            summary: "Load a PNG or multi-layer EXR image sequence frame by frame",
            inputs: vec![],
            outputs: vec![req("image", SocketType::Image)],
            params_schema: json!({
                "type": "object",
                "properties": {
                    "dir": {"type": "string", "description": "Directory containing 000000.exr or 000000.png frames"},
                    "pattern": {"type": "string", "description": "Path pattern with {frame:06}, <frame:06>, or ####"},
                    "pass": {"type": "string", "default": "color", "description": "Multi-layer EXR pass/layer name"},
                    "colorspace": {"type": "string", "enum": ["auto", "srgb", "linear"], "default": "auto"},
                    "premultiplied": {"type": "boolean", "description": "Defaults to false for PNG and true for EXR"},
                    "frame_offset": {"type": "integer", "default": 0},
                    "missing": {"type": "string", "enum": ["error", "black"], "default": "error"}
                }
            }),
        },
        NodeTypeSpec {
            node_type: "solid_color",
            summary: "Generate a constant straight linear RGBA color buffer (premultiplied internally)",
            inputs: vec![],
            outputs: vec![req("image", SocketType::Image)],
            params_schema: json!({
                "type": "object",
                "required": ["width", "height"],
                "properties": {
                    "width": {"type": "integer", "minimum": 1, "maximum": MAX_COMPOSITE_DIM},
                    "height": {"type": "integer", "minimum": 1, "maximum": MAX_COMPOSITE_DIM},
                    "color": {"type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4, "default": [0.0, 0.0, 0.0, 1.0]}
                }
            }),
        },
        NodeTypeSpec {
            node_type: "alpha_over",
            summary: "Composite foreground over background using premultiplied Porter-Duff over",
            inputs: vec![
                req("fg", SocketType::Image),
                req("bg", SocketType::Image),
                opt("mask", SocketType::Mask),
            ],
            outputs: vec![req("image", SocketType::Image)],
            params_schema: json!({
                "type": "object",
                "properties": {
                    "factor": {"type": "number", "minimum": 0.0, "maximum": 1.0, "default": 1.0}
                }
            }),
        },
        NodeTypeSpec {
            node_type: "mix",
            summary: "Blend two images using mix, add, multiply, or screen in linear light",
            inputs: vec![
                req("a", SocketType::Image),
                req("b", SocketType::Image),
                opt("mask", SocketType::Mask),
            ],
            outputs: vec![req("image", SocketType::Image)],
            params_schema: json!({
                "type": "object",
                "properties": {
                    "mode": {"type": "string", "enum": ["mix", "add", "multiply", "screen"], "default": "mix"},
                    "factor": {"type": "number", "minimum": 0.0, "maximum": 1.0, "default": 1.0}
                }
            }),
        },
        NodeTypeSpec {
            node_type: "exposure",
            summary: "Scale linear RGB by exp2(stops)",
            inputs: vec![
                req("image", SocketType::Image),
                opt("mask", SocketType::Mask),
            ],
            outputs: vec![req("image", SocketType::Image)],
            params_schema: json!({
                "type": "object",
                "properties": {
                    "stops": {"type": "number", "minimum": -MAX_EXPOSURE_STOPS, "maximum": MAX_EXPOSURE_STOPS, "default": 0.0}
                }
            }),
        },
        NodeTypeSpec {
            node_type: "color_balance",
            summary: "Apply per-channel lift/gamma/gain color balance in linear light",
            inputs: vec![
                req("image", SocketType::Image),
                opt("mask", SocketType::Mask),
            ],
            outputs: vec![req("image", SocketType::Image)],
            params_schema: json!({
                "type": "object",
                "properties": {
                    "lift": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3, "default": [0.0, 0.0, 0.0]},
                    "gamma": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3, "default": [1.0, 1.0, 1.0]},
                    "gain": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3, "default": [1.0, 1.0, 1.0]}
                }
            }),
        },
        NodeTypeSpec {
            node_type: "hue_saturation",
            summary: "Shift hue and scale saturation and value in HSV space",
            inputs: vec![
                req("image", SocketType::Image),
                opt("mask", SocketType::Mask),
            ],
            outputs: vec![req("image", SocketType::Image)],
            params_schema: json!({
                "type": "object",
                "properties": {
                    "hue_degrees": {"type": "number", "default": 0.0},
                    "saturation": {"type": "number", "minimum": 0.0, "maximum": 10.0, "default": 1.0},
                    "value": {"type": "number", "minimum": 0.0, "maximum": 10.0, "default": 1.0}
                }
            }),
        },
        NodeTypeSpec {
            node_type: "gaussian_blur",
            summary: "Apply separable normalized 1D Gaussian blur with clamp-to-edge boundaries",
            inputs: vec![req("image", SocketType::Image)],
            outputs: vec![req("image", SocketType::Image)],
            params_schema: json!({
                "type": "object",
                "properties": {
                    "radius": {"type": "number", "minimum": 0.0, "maximum": MAX_BLUR_RADIUS, "default": 0.0}
                }
            }),
        },
        NodeTypeSpec {
            node_type: "transform",
            summary: "Translate, rotate, scale, and optionally resize an image with bilinear filtering",
            inputs: vec![req("image", SocketType::Image)],
            outputs: vec![req("image", SocketType::Image)],
            params_schema: json!({
                "type": "object",
                "properties": {
                    "width": {"type": "integer", "minimum": 1, "maximum": MAX_COMPOSITE_DIM},
                    "height": {"type": "integer", "minimum": 1, "maximum": MAX_COMPOSITE_DIM},
                    "translate_x": {"type": "number", "default": 0.0},
                    "translate_y": {"type": "number", "default": 0.0},
                    "rotate_degrees": {"type": "number", "default": 0.0},
                    "scale_x": {"type": "number", "default": 1.0},
                    "scale_y": {"type": "number", "default": 1.0}
                }
            }),
        },
        NodeTypeSpec {
            node_type: "chroma_key",
            summary: "Key out a background color producing a soft matte and keyed premultiplied image",
            inputs: vec![req("image", SocketType::Image)],
            outputs: vec![
                req("image", SocketType::Image),
                req("mask", SocketType::Mask),
            ],
            params_schema: json!({
                "type": "object",
                "properties": {
                    "key_color": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3, "default": [0.0, 1.0, 0.0]},
                    "low": {"type": "number", "minimum": 0.0, "default": 0.15},
                    "high": {"type": "number", "minimum": 0.0, "default": 0.45},
                    "tolerance": {"type": "number", "minimum": 0.0, "description": "Alias setting low = 0.5 * tolerance, high = tolerance"}
                }
            }),
        },
        NodeTypeSpec {
            node_type: "color_spill",
            summary: "Suppress color spill from green, blue, or red screen backgrounds",
            inputs: vec![
                req("image", SocketType::Image),
                opt("mask", SocketType::Mask),
            ],
            outputs: vec![req("image", SocketType::Image)],
            params_schema: json!({
                "type": "object",
                "properties": {
                    "channel": {"type": "string", "enum": ["green", "blue", "red"], "default": "green"},
                    "strength": {"type": "number", "minimum": 0.0, "maximum": 1.0, "default": 1.0}
                }
            }),
        },
        NodeTypeSpec {
            node_type: "box_mask",
            summary: "Generate a rectangular feathered scalar mask",
            inputs: vec![],
            outputs: vec![req("mask", SocketType::Mask)],
            params_schema: json!({
                "type": "object",
                "required": ["width", "height"],
                "properties": {
                    "width": {"type": "integer", "minimum": 1, "maximum": MAX_COMPOSITE_DIM},
                    "height": {"type": "integer", "minimum": 1, "maximum": MAX_COMPOSITE_DIM},
                    "center_x": {"type": "number"},
                    "center_y": {"type": "number"},
                    "size_x": {"type": "number", "exclusiveMinimum": 0.0},
                    "size_y": {"type": "number", "exclusiveMinimum": 0.0},
                    "feather": {"type": "number", "minimum": 0.0, "default": 0.0},
                    "invert": {"type": "boolean", "default": false}
                }
            }),
        },
        NodeTypeSpec {
            node_type: "ellipse_mask",
            summary: "Generate an elliptical feathered scalar mask",
            inputs: vec![],
            outputs: vec![req("mask", SocketType::Mask)],
            params_schema: json!({
                "type": "object",
                "required": ["width", "height"],
                "properties": {
                    "width": {"type": "integer", "minimum": 1, "maximum": MAX_COMPOSITE_DIM},
                    "height": {"type": "integer", "minimum": 1, "maximum": MAX_COMPOSITE_DIM},
                    "center_x": {"type": "number"},
                    "center_y": {"type": "number"},
                    "radius_x": {"type": "number", "exclusiveMinimum": 0.0},
                    "radius_y": {"type": "number", "exclusiveMinimum": 0.0},
                    "feather": {"type": "number", "minimum": 0.0, "default": 0.0},
                    "invert": {"type": "boolean", "default": false}
                }
            }),
        },
        NodeTypeSpec {
            node_type: "id_mask",
            summary: "Extract a binary mask matching a target numeric object_id or linear RGB color",
            inputs: vec![req("image", SocketType::Image)],
            outputs: vec![req("mask", SocketType::Mask)],
            params_schema: json!({
                "type": "object",
                "properties": {
                    "object_id": {"type": "integer", "minimum": 0},
                    "color": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3},
                    "tolerance": {"type": "number", "minimum": 0.0}
                }
            }),
        },
        NodeTypeSpec {
            node_type: "spline_mask",
            summary: "Evaluate a keyframed closed cubic Bezier spline mask stored in scene.masks",
            inputs: vec![],
            outputs: vec![req("mask", SocketType::Mask)],
            params_schema: json!({
                "type": "object",
                "required": ["mask"],
                "properties": {
                    "mask": {"type": "string", "description": "Spline mask ID stored in scene.masks"}
                }
            }),
        },
        NodeTypeSpec {
            node_type: "output",
            summary: "Terminal output sink of the composite graph",
            inputs: vec![req("image", SocketType::Image)],
            outputs: vec![],
            params_schema: json!({"type": "object", "properties": {}}),
        },
    ]
}

/// Look up a node type specification by name.
pub fn find_node_spec(node_type: &str) -> Option<NodeTypeSpec> {
    node_type_specs()
        .into_iter()
        .find(|spec| spec.node_type == node_type)
}

fn known_type_names() -> Vec<&'static str> {
    vec![
        "image_input",
        "sequence_input",
        "solid_color",
        "alpha_over",
        "mix",
        "exposure",
        "color_balance",
        "hue_saturation",
        "gaussian_blur",
        "transform",
        "chroma_key",
        "color_spill",
        "box_mask",
        "ellipse_mask",
        "id_mask",
        "spline_mask",
        "output",
    ]
}

fn param_f64(
    params: &BTreeMap<String, Value>,
    key: &str,
    default: f64,
    path: &str,
) -> Result<f64, Error> {
    let Some(val) = params.get(key) else {
        return Ok(default);
    };
    let Some(num) = val.as_f64() else {
        return Err(Error::new(
            Code::CompositeInvalidParameter,
            format!("{path}/{key}"),
            format!("parameter {key} must be a finite number"),
        ));
    };
    if !num.is_finite() {
        return Err(Error::new(
            Code::CompositeInvalidParameter,
            format!("{path}/{key}"),
            format!("parameter {key} must be finite"),
        ));
    }
    Ok(num)
}

fn param_u32_dim(
    params: &BTreeMap<String, Value>,
    key: &str,
    required: bool,
    path: &str,
) -> Result<Option<u32>, Error> {
    let Some(val) = params.get(key) else {
        return if required {
            Err(Error::new(
                Code::CompositeInvalidParameter,
                format!("{path}/{key}"),
                format!("missing required dimension parameter {key}"),
            ))
        } else {
            Ok(None)
        };
    };
    let Some(num) = val.as_u64() else {
        return Err(Error::new(
            Code::CompositeInvalidParameter,
            format!("{path}/{key}"),
            format!("parameter {key} must be a positive integer"),
        ));
    };
    if num == 0 {
        return Err(Error::new(
            Code::CompositeInvalidParameter,
            format!("{path}/{key}"),
            format!("parameter {key} must be >= 1"),
        ));
    }
    if num > u64::from(MAX_COMPOSITE_DIM) {
        return Err(Error::new(
            Code::LimitExceeded,
            format!("{path}/{key}"),
            format!("dimension {key}={num} exceeds maximum {MAX_COMPOSITE_DIM}"),
        ));
    }
    Ok(Some(num as u32))
}

fn param_vec(
    params: &BTreeMap<String, Value>,
    key: &str,
    len: usize,
    path: &str,
) -> Result<Option<Vec<f64>>, Error> {
    let Some(val) = params.get(key) else {
        return Ok(None);
    };
    let Some(arr) = val.as_array() else {
        return Err(Error::new(
            Code::CompositeInvalidParameter,
            format!("{path}/{key}"),
            format!("parameter {key} must be an array of {len} numbers"),
        ));
    };
    if arr.len() != len {
        return Err(Error::new(
            Code::CompositeInvalidParameter,
            format!("{path}/{key}"),
            format!("parameter {key} must have exactly {len} numbers"),
        ));
    }
    let mut out = Vec::with_capacity(len);
    for item in arr {
        let Some(n) = item.as_f64().filter(|v| v.is_finite()) else {
            return Err(Error::new(
                Code::CompositeInvalidParameter,
                format!("{path}/{key}"),
                format!("parameter {key} must contain only finite numbers"),
            ));
        };
        out.push(n);
    }
    Ok(Some(out))
}

fn validate_colorspace(params: &BTreeMap<String, Value>, path: &str) -> Result<(), Error> {
    if let Some(val) = params.get("colorspace") {
        let ok = val
            .as_str()
            .is_some_and(|s| matches!(s, "auto" | "srgb" | "linear"));
        if !ok {
            return Err(Error::new(
                Code::CompositeInvalidParameter,
                format!("{path}/colorspace"),
                "colorspace must be \"auto\", \"srgb\", or \"linear\"",
            ));
        }
    }
    if let Some(val) = params.get("premultiplied") {
        if !val.is_boolean() {
            return Err(Error::new(
                Code::CompositeInvalidParameter,
                format!("{path}/premultiplied"),
                "premultiplied must be a boolean",
            ));
        }
    }
    Ok(())
}

fn validate_frame_pattern_width(pattern: &str, path: &str) -> Result<(), Error> {
    for (open, close) in [("{frame", '}'), ("<frame", '>')] {
        if let Some(start) = pattern.find(open) {
            let after = &pattern[start + open.len()..];
            if let Some(end_rel) = after.find(close) {
                let spec = &after[..end_rel];
                if let Some(raw_width) = spec
                    .strip_prefix(':')
                    .and_then(|s| s.strip_prefix('0').or(Some(s)))
                {
                    if !raw_width.is_empty() {
                        let parsed = raw_width.parse::<usize>().map_err(|_| {
                            Error::new(
                                Code::CompositeInvalidParameter,
                                path,
                                format!("invalid frame format width {raw_width}"),
                            )
                        })?;
                        if parsed > MAX_PATTERN_WIDTH {
                            return Err(Error::new(
                                Code::CompositeInvalidParameter,
                                path,
                                format!(
                                    "frame pattern width {parsed} exceeds maximum {MAX_PATTERN_WIDTH}"
                                ),
                            ));
                        }
                    }
                }
            }
        }
    }
    if let Some(start) = pattern.find('#') {
        let count = pattern[start..].bytes().take_while(|&b| b == b'#').count();
        if count > MAX_PATTERN_WIDTH {
            return Err(Error::new(
                Code::CompositeInvalidParameter,
                path,
                format!("frame pattern '#' count {count} exceeds maximum {MAX_PATTERN_WIDTH}"),
            ));
        }
    }
    Ok(())
}

/// Validates one node's parameters and returns optional static output dimensions `(width, height)`.
pub fn validate_node_params(
    node_id: &str,
    node: &CompositeNode,
) -> Result<Option<(u32, u32)>, Error> {
    let path = format!("/nodes/{node_id}/params");
    let p = &node.params;
    match node.node_type.as_str() {
        "image_input" => {
            let valid_path = p
                .get("path")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            if !valid_path {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    format!("{path}/path"),
                    "image_input requires a non-empty string path",
                ));
            }
            if let Some(v) = p.get("pass") {
                if !v.is_string() {
                    return Err(Error::new(
                        Code::CompositeInvalidParameter,
                        format!("{path}/pass"),
                        "pass must be a string",
                    ));
                }
            }
            validate_colorspace(p, &path)?;
            Ok(None)
        }
        "sequence_input" => {
            let has_dir = p
                .get("dir")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            let has_pat = p
                .get("pattern")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            if !has_dir && !has_pat {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    path,
                    "sequence_input requires either non-empty \"dir\" or \"pattern\"",
                ));
            }
            if let Some(pat) = p.get("pattern").and_then(Value::as_str) {
                validate_frame_pattern_width(pat, &format!("{path}/pattern"))?;
            }
            if let Some(v) = p.get("missing") {
                if !v.as_str().is_some_and(|s| matches!(s, "error" | "black")) {
                    return Err(Error::new(
                        Code::CompositeInvalidParameter,
                        format!("{path}/missing"),
                        "missing must be \"error\" or \"black\"",
                    ));
                }
            }
            if let Some(v) = p.get("frame_offset") {
                if v.as_i64().is_none() {
                    return Err(Error::new(
                        Code::CompositeInvalidParameter,
                        format!("{path}/frame_offset"),
                        "frame_offset must be an integer",
                    ));
                }
            }
            validate_colorspace(p, &path)?;
            Ok(None)
        }
        "solid_color" => {
            let w = param_u32_dim(p, "width", true, &path)?.unwrap_or(1);
            let h = param_u32_dim(p, "height", true, &path)?.unwrap_or(1);
            let _ = param_vec(p, "color", 4, &path)?;
            Ok(Some((w, h)))
        }
        "alpha_over" => {
            let f = param_f64(p, "factor", 1.0, &path)?;
            if !(0.0..=1.0).contains(&f) {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    format!("{path}/factor"),
                    format!("factor {f} must be in 0.0..=1.0"),
                ));
            }
            Ok(None)
        }
        "mix" => {
            if let Some(v) = p.get("mode") {
                if !v
                    .as_str()
                    .is_some_and(|s| matches!(s, "mix" | "add" | "multiply" | "screen"))
                {
                    return Err(Error::new(
                        Code::CompositeInvalidParameter,
                        format!("{path}/mode"),
                        "mode must be \"mix\", \"add\", \"multiply\", or \"screen\"",
                    ));
                }
            }
            let f = param_f64(p, "factor", 1.0, &path)?;
            if !(0.0..=1.0).contains(&f) {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    format!("{path}/factor"),
                    format!("factor {f} must be in 0.0..=1.0"),
                ));
            }
            Ok(None)
        }
        "exposure" => {
            let stops = param_f64(p, "stops", 0.0, &path)?;
            if !(-MAX_EXPOSURE_STOPS..=MAX_EXPOSURE_STOPS).contains(&stops) {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    format!("{path}/stops"),
                    format!(
                        "stops {stops} must be in -{MAX_EXPOSURE_STOPS}..={MAX_EXPOSURE_STOPS}"
                    ),
                ));
            }
            Ok(None)
        }
        "color_balance" => {
            let _ = param_vec(p, "lift", 3, &path)?;
            if let Some(gamma) = param_vec(p, "gamma", 3, &path)? {
                if gamma.iter().any(|&g| g <= 0.0) {
                    return Err(Error::new(
                        Code::CompositeInvalidParameter,
                        format!("{path}/gamma"),
                        "all gamma components must be > 0.0",
                    ));
                }
            }
            let _ = param_vec(p, "gain", 3, &path)?;
            Ok(None)
        }
        "hue_saturation" => {
            let _ = param_f64(p, "hue_degrees", 0.0, &path)?;
            let sat = param_f64(p, "saturation", 1.0, &path)?;
            if !(0.0..=10.0).contains(&sat) {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    format!("{path}/saturation"),
                    format!("saturation {sat} must be in 0.0..=10.0"),
                ));
            }
            let val = param_f64(p, "value", 1.0, &path)?;
            if !(0.0..=10.0).contains(&val) {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    format!("{path}/value"),
                    format!("value {val} must be in 0.0..=10.0"),
                ));
            }
            Ok(None)
        }
        "gaussian_blur" => {
            let radius = param_f64(p, "radius", 0.0, &path)?;
            if !(0.0..=MAX_BLUR_RADIUS).contains(&radius) {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    format!("{path}/radius"),
                    format!("radius {radius} must be in 0.0..={MAX_BLUR_RADIUS}"),
                ));
            }
            Ok(None)
        }
        "transform" => {
            let w = param_u32_dim(p, "width", false, &path)?;
            let h = param_u32_dim(p, "height", false, &path)?;
            if w.is_some() != h.is_some() {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    path,
                    "transform width and height must be specified together",
                ));
            }
            let _ = param_f64(p, "translate_x", 0.0, &path)?;
            let _ = param_f64(p, "translate_y", 0.0, &path)?;
            let _ = param_f64(p, "rotate_degrees", 0.0, &path)?;
            let sx = param_f64(p, "scale_x", 1.0, &path)?;
            let sy = param_f64(p, "scale_y", 1.0, &path)?;
            if sx == 0.0 || sy == 0.0 {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    path,
                    "scale_x and scale_y must be non-zero",
                ));
            }
            Ok(w.zip(h))
        }
        "chroma_key" => {
            let _ = param_vec(p, "key_color", 3, &path)?;
            let (low, high) = if p.contains_key("tolerance") {
                let tol = param_f64(p, "tolerance", 0.3, &path)?;
                if tol < 0.0 {
                    return Err(Error::new(
                        Code::CompositeInvalidParameter,
                        format!("{path}/tolerance"),
                        "tolerance must be >= 0.0",
                    ));
                }
                (tol * 0.5, tol)
            } else {
                (
                    param_f64(p, "low", 0.15, &path)?,
                    param_f64(p, "high", 0.45, &path)?,
                )
            };
            if low < 0.0 || high < low {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    path,
                    format!("chroma_key thresholds require 0.0 <= low ({low}) <= high ({high})"),
                ));
            }
            Ok(None)
        }
        "color_spill" => {
            if let Some(v) = p.get("channel") {
                if !v
                    .as_str()
                    .is_some_and(|s| matches!(s, "green" | "blue" | "red"))
                {
                    return Err(Error::new(
                        Code::CompositeInvalidParameter,
                        format!("{path}/channel"),
                        "channel must be \"green\", \"blue\", or \"red\"",
                    ));
                }
            }
            let strength = param_f64(p, "strength", 1.0, &path)?;
            if !(0.0..=1.0).contains(&strength) {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    format!("{path}/strength"),
                    format!("strength {strength} must be in 0.0..=1.0"),
                ));
            }
            Ok(None)
        }
        "box_mask" => {
            let w = param_u32_dim(p, "width", true, &path)?.unwrap_or(1);
            let h = param_u32_dim(p, "height", true, &path)?.unwrap_or(1);
            let sx = param_f64(p, "size_x", f64::from(w) * 0.5, &path)?;
            let sy = param_f64(p, "size_y", f64::from(h) * 0.5, &path)?;
            if sx <= 0.0 || sy <= 0.0 {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    path,
                    "box_mask size_x and size_y must be > 0.0",
                ));
            }
            let feather = param_f64(p, "feather", 0.0, &path)?;
            if feather < 0.0 {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    format!("{path}/feather"),
                    "feather must be >= 0.0",
                ));
            }
            Ok(Some((w, h)))
        }
        "ellipse_mask" => {
            let w = param_u32_dim(p, "width", true, &path)?.unwrap_or(1);
            let h = param_u32_dim(p, "height", true, &path)?.unwrap_or(1);
            let rx = param_f64(p, "radius_x", f64::from(w) * 0.25, &path)?;
            let ry = param_f64(p, "radius_y", f64::from(h) * 0.25, &path)?;
            if rx <= 0.0 || ry <= 0.0 {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    path,
                    "ellipse_mask radius_x and radius_y must be > 0.0",
                ));
            }
            let feather = param_f64(p, "feather", 0.0, &path)?;
            if feather < 0.0 {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    format!("{path}/feather"),
                    "feather must be >= 0.0",
                ));
            }
            Ok(Some((w, h)))
        }
        "id_mask" => {
            let has_id = p.contains_key("object_id");
            let has_color = p.contains_key("color");
            if !has_id && !has_color {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    path,
                    "id_mask requires either \"object_id\" or \"color\"",
                ));
            }
            if let Some(v) = p.get("object_id") {
                if v.as_u64().is_none() {
                    return Err(Error::new(
                        Code::CompositeInvalidParameter,
                        format!("{path}/object_id"),
                        "object_id must be a non-negative integer",
                    ));
                }
            }
            let _ = param_vec(p, "color", 3, &path)?;
            let tol = param_f64(p, "tolerance", if has_id { 0.25 } else { 0.01 }, &path)?;
            if tol < 0.0 {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    format!("{path}/tolerance"),
                    "tolerance must be >= 0.0",
                ));
            }
            Ok(None)
        }
        "spline_mask" => {
            let valid = p.get("mask").and_then(Value::as_str).is_some_and(valid_id);
            if !valid {
                return Err(Error::new(
                    Code::CompositeInvalidParameter,
                    format!("{path}/mask"),
                    "spline_mask requires a valid non-empty mask ID string",
                ));
            }
            Ok(None)
        }
        "output" => Ok(None),
        other => Err(Error::new(
            Code::CompositeUnknownNode,
            format!("/nodes/{node_id}/type"),
            format!("unknown composite node type {}", quoted(other)),
        )
        .hint(did_you_mean(other, known_type_names()))),
    }
}

/// Computes deterministic topological order using Kahn's algorithm with a `BTreeSet` queue.
/// On cycle, returns the cycle node IDs in deterministic order.
pub fn topological_order(graph: &CompositeGraphDoc) -> Result<Vec<String>, Vec<String>> {
    let mut indegree: BTreeMap<&str, usize> = BTreeMap::new();
    let mut adj: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for id in graph.nodes.keys() {
        indegree.insert(id.as_str(), 0);
        adj.entry(id.as_str()).or_default();
    }
    for link in &graph.links {
        if graph.nodes.contains_key(&link.from_node)
            && graph.nodes.contains_key(&link.to_node)
            && adj
                .entry(link.from_node.as_str())
                .or_default()
                .insert(link.to_node.as_str())
        {
            if let Some(d) = indegree.get_mut(link.to_node.as_str()) {
                *d += 1;
            }
        }
    }

    let mut ready: BTreeSet<&str> = indegree
        .iter()
        .filter(|&(_, &d)| d == 0)
        .map(|(&id, _)| id)
        .collect();
    let mut order = Vec::with_capacity(graph.nodes.len());
    while let Some(id) = ready.iter().next().copied() {
        ready.remove(id);
        order.push(id.to_owned());
        if let Some(nexts) = adj.get(id) {
            for &nxt in nexts {
                if let Some(d) = indegree.get_mut(nxt) {
                    *d = d.saturating_sub(1);
                    if *d == 0 {
                        ready.insert(nxt);
                    }
                }
            }
        }
    }
    if order.len() == graph.nodes.len() {
        return Ok(order);
    }

    // Extract deterministic cycle node IDs via DFS over nodes still having indegree > 0.
    let remaining: BTreeSet<&str> = indegree
        .iter()
        .filter(|&(_, &d)| d > 0)
        .map(|(&id, _)| id)
        .collect();
    let mut visited: BTreeSet<&str> = BTreeSet::new();
    let mut stack: Vec<&str> = Vec::new();
    for &start in &remaining {
        if visited.contains(start) {
            continue;
        }
        if let Some(cycle) = find_cycle_dfs(start, &adj, &remaining, &mut visited, &mut stack) {
            return Err(cycle);
        }
    }
    Err(remaining.into_iter().map(str::to_owned).collect())
}

fn find_cycle_dfs<'a>(
    node: &'a str,
    adj: &BTreeMap<&'a str, BTreeSet<&'a str>>,
    remaining: &BTreeSet<&'a str>,
    visited: &mut BTreeSet<&'a str>,
    stack: &mut Vec<&'a str>,
) -> Option<Vec<String>> {
    if let Some(pos) = stack.iter().position(|&n| n == node) {
        let mut cycle: Vec<String> = stack[pos..].iter().map(|&s| s.to_owned()).collect();
        cycle.push(node.to_owned());
        return Some(cycle);
    }
    if visited.contains(node) {
        return None;
    }
    visited.insert(node);
    stack.push(node);
    if let Some(nexts) = adj.get(node) {
        for &nxt in nexts {
            if remaining.contains(nxt) {
                if let Some(cycle) = find_cycle_dfs(nxt, adj, remaining, visited, stack) {
                    return Some(cycle);
                }
            }
        }
    }
    stack.pop();
    None
}

/// Validates a complete composite graph and returns its deterministic topological node order.
pub fn validate_graph(graph: &CompositeGraphDoc) -> Result<Vec<String>, Error> {
    if graph.nodes.is_empty() {
        return Err(Error::new(
            Code::CompositeMissingInput,
            "/nodes",
            "composite graph must contain at least one output node",
        ));
    }
    if graph.nodes.len() > MAX_COMPOSITE_NODES {
        return Err(Error::new(
            Code::LimitExceeded,
            "/nodes",
            format!(
                "composite graph has {} nodes; maximum is {MAX_COMPOSITE_NODES}",
                graph.nodes.len()
            ),
        ));
    }

    let mut specs: BTreeMap<&str, NodeTypeSpec> = BTreeMap::new();
    let mut static_dims: BTreeMap<&str, Option<(u32, u32)>> = BTreeMap::new();
    let mut outputs = Vec::new();

    for (id, node) in &graph.nodes {
        if !valid_id(id) {
            return Err(Error::new(
                Code::CompositeInvalidParameter,
                format!("/nodes/{id}"),
                format!("invalid node ID {}", quoted(id)),
            )
            .hint("use 1..=128 characters from A-Z, a-z, 0-9, _, -"));
        }
        let Some(spec) = find_node_spec(&node.node_type) else {
            return Err(Error::new(
                Code::CompositeUnknownNode,
                format!("/nodes/{id}/type"),
                format!("unknown composite node type {}", quoted(&node.node_type)),
            )
            .hint(did_you_mean(&node.node_type, known_type_names())));
        };
        let dims = validate_node_params(id, node)?;
        if node.node_type == "output" {
            outputs.push(id.as_str());
        }
        specs.insert(id.as_str(), spec);
        static_dims.insert(id.as_str(), dims);
    }

    if outputs.is_empty() {
        return Err(Error::new(
            Code::CompositeMissingInput,
            "/nodes",
            "composite graph requires an \"output\" node",
        ));
    }
    if outputs.len() > 1 {
        return Err(Error::new(
            Code::CompositeInvalidParameter,
            "/nodes",
            format!(
                "composite graph must have exactly one \"output\" node, found {}",
                outputs.join(", ")
            ),
        ));
    }

    // Validate links and track connected destination sockets.
    let mut incoming: BTreeMap<(&str, &str), (&str, &str)> = BTreeMap::new();
    for (idx, link) in graph.links.iter().enumerate() {
        let lp = format!("/links/{idx}");
        let Some(from_spec) = specs.get(link.from_node.as_str()) else {
            return Err(Error::new(
                Code::CompositeMissingInput,
                format!("{lp}/from_node"),
                format!(
                    "link references unknown source node {}",
                    quoted(&link.from_node)
                ),
            ));
        };
        let Some(to_spec) = specs.get(link.to_node.as_str()) else {
            return Err(Error::new(
                Code::CompositeMissingInput,
                format!("{lp}/to_node"),
                format!(
                    "link references unknown destination node {}",
                    quoted(&link.to_node)
                ),
            ));
        };
        let Some(out_sock) = from_spec
            .outputs
            .iter()
            .find(|s| s.name == link.from_socket)
        else {
            return Err(Error::new(
                Code::CompositeMissingInput,
                format!("{lp}/from_socket"),
                format!(
                    "node {} ({}) has no output socket {}",
                    quoted(&link.from_node),
                    from_spec.node_type,
                    quoted(&link.from_socket)
                ),
            ));
        };
        let Some(in_sock) = to_spec.inputs.iter().find(|s| s.name == link.to_socket) else {
            return Err(Error::new(
                Code::CompositeMissingInput,
                format!("{lp}/to_socket"),
                format!(
                    "node {} ({}) has no input socket {}",
                    quoted(&link.to_node),
                    to_spec.node_type,
                    quoted(&link.to_socket)
                ),
            ));
        };
        if out_sock.socket_type != in_sock.socket_type {
            return Err(Error::new(
                Code::CompositeTypeMismatch,
                lp,
                format!(
                    "cannot connect {}.{} ({}) to {}.{} ({})",
                    link.from_node,
                    link.from_socket,
                    out_sock.socket_type.as_str(),
                    link.to_node,
                    link.to_socket,
                    in_sock.socket_type.as_str()
                ),
            ));
        }
        let key = (link.to_node.as_str(), link.to_socket.as_str());
        if incoming.contains_key(&key) {
            return Err(Error::new(
                Code::CompositeInvalidParameter,
                lp,
                format!(
                    "input socket {}.{} already has an incoming link",
                    link.to_node, link.to_socket
                ),
            ));
        }
        incoming.insert(key, (link.from_node.as_str(), link.from_socket.as_str()));
    }

    // Check required inputs.
    for (id, spec) in &specs {
        for inp in &spec.inputs {
            if inp.required && !incoming.contains_key(&(*id, inp.name)) {
                return Err(Error::new(
                    Code::CompositeMissingInput,
                    format!("/nodes/{id}"),
                    format!(
                        "node {} ({}) is missing required input {}",
                        quoted(id),
                        spec.node_type,
                        quoted(inp.name)
                    ),
                ));
            }
        }
    }

    // Check acyclicity.
    let order = topological_order(graph).map_err(|cycle| {
        let mut details = Map::new();
        details.insert("cycle".into(), json!(cycle));
        Error::new(
            Code::CompositeCycle,
            "/links",
            format!("composite graph contains a cycle: {}", cycle.join(" -> ")),
        )
        .hint("remove or redirect one of the links in the cycle")
        .details(details)
    })?;

    // Propagate known static dimensions to catch mismatches early.
    let mut node_dims: BTreeMap<&str, (u32, u32)> = BTreeMap::new();
    for id in &order {
        let id_s = id.as_str();
        let node = &graph.nodes[id_s];
        let spec = &specs[id_s];
        if let Some(explicit) = static_dims.get(id_s).copied().flatten() {
            node_dims.insert(id_s, explicit);
            continue;
        }
        let mut expected: Option<(u32, u32)> = None;
        for inp in &spec.inputs {
            if let Some(&(src, _)) = incoming.get(&(id_s, inp.name)) {
                if let Some(&d) = node_dims.get(src) {
                    match expected {
                        None => expected = Some(d),
                        Some(prev) if prev != d => {
                            return Err(Error::new(
                                Code::CompositeSizeMismatch,
                                format!("/nodes/{id_s}"),
                                format!(
                                    "node {} ({}) received mismatched input dimensions {}x{} and {}x{}",
                                    quoted(id_s),
                                    node.node_type,
                                    prev.0,
                                    prev.1,
                                    d.0,
                                    d.1
                                ),
                            )
                            .hint("insert a transform node to resize inputs to matching dimensions"));
                        }
                        Some(_) => {}
                    }
                }
            }
        }
        if let Some(d) = expected {
            node_dims.insert(id_s, d);
        }
    }

    Ok(order)
}

/// Collects structural validation issues without aborting on the first failure.
pub fn collect_graph_issues(graph: &CompositeGraphDoc) -> Vec<CompositeIssue> {
    let mut issues = Vec::new();
    if let Err(err) = validate_graph(graph) {
        issues.push(CompositeIssue {
            code: err.code.as_str().to_owned(),
            path: err.path,
            message: err.message,
            node: None,
        });
    }
    issues
}

/// Validates all composite graphs stored in `scene`.
pub(crate) fn validate(scene: &Scene) -> scene::Result<()> {
    for (id, graph) in &scene.composite_graphs {
        if !valid_id(id) {
            return fail(format!("invalid composite graph ID: {id}"));
        }
        if let Err(err) = validate_graph(graph) {
            return fail(format!("composite graph {id}: {}", err.message));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycle_detection_reports_nodes() {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "a".into(),
            CompositeNode {
                node_type: "exposure".into(),
                params: BTreeMap::new(),
            },
        );
        nodes.insert(
            "b".into(),
            CompositeNode {
                node_type: "exposure".into(),
                params: BTreeMap::new(),
            },
        );
        nodes.insert(
            "out".into(),
            CompositeNode {
                node_type: "output".into(),
                params: BTreeMap::new(),
            },
        );
        let graph = CompositeGraphDoc {
            nodes,
            links: vec![
                CompositeLink {
                    from_node: "a".into(),
                    from_socket: "image".into(),
                    to_node: "b".into(),
                    to_socket: "image".into(),
                },
                CompositeLink {
                    from_node: "b".into(),
                    from_socket: "image".into(),
                    to_node: "a".into(),
                    to_socket: "image".into(),
                },
                CompositeLink {
                    from_node: "b".into(),
                    from_socket: "image".into(),
                    to_node: "out".into(),
                    to_socket: "image".into(),
                },
            ],
        };
        let err = validate_graph(&graph).expect_err("must detect cycle");
        assert_eq!(err.code, Code::CompositeCycle);
        assert!(err.message.contains('a') && err.message.contains('b'));
    }
}
