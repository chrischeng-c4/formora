//! Declarative game UI document types, limits, template bindings, and validation (#180).
//!
//! Coordinates are authored in reference `1920 x 1080` pixels (top-left origin, `+X` right,
//! `+Y` down) and scaled proportionally by `viewport_height / 1080.0`.
use crate::error::{Code, Error, quoted};
use crate::game::{GameValue, MAX_EVENT_PAYLOAD_BYTES};
use crate::image::ImageAsset;
use crate::operation::Result;
use crate::scene::valid_id;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Reference viewport width in pixels.
pub const UI_REF_WIDTH: f64 = 1920.0;
/// Reference viewport height in pixels (scaling factor is `height / 1080.0`).
pub const UI_REF_HEIGHT: f64 = 1080.0;
/// Maximum number of UI documents stored per scene.
pub const MAX_UI_DOCUMENTS: usize = 256;
/// Maximum total number of nodes in a single UI document.
pub const MAX_UI_NODES: usize = 2_000;
/// Maximum nesting depth of a UI node tree (root node has depth 1).
pub const MAX_UI_DEPTH: usize = 32;
/// Minimum allowed viewport dimension in pixels.
pub const MIN_UI_SIZE: u32 = 1;
/// Maximum allowed viewport dimension in pixels.
pub const MAX_UI_SIZE: u32 = 8192;
/// Default font size in reference pixels.
pub const DEFAULT_UI_FONT_SIZE: f64 = 24.0;
/// Maximum allowed font size in reference pixels.
pub const MAX_UI_FONT_SIZE: f64 = 1024.0;
/// Maximum allowed layout coordinate / margin / padding / spacing value in reference pixels.
pub const MAX_UI_EXTENT: f64 = 100_000.0;
/// Permitted UI node `kind` strings.
pub const UI_NODE_KINDS: [&str; 5] = ["panel", "text", "image", "button", "bar"];

fn default_true() -> bool {
    true
}

fn default_one() -> f64 {
    1.0
}

fn is_true(b: &bool) -> bool {
    *b
}

fn is_zero_f64(v: &f64) -> bool {
    *v == 0.0
}

/// Anchor point within the parent content box.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UiAnchor {
    #[default]
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl UiAnchor {
    /// Returns horizontal alignment factor (`0` = left, `1` = center, `2` = right).
    pub const fn horiz(self) -> u8 {
        match self {
            Self::TopLeft | Self::CenterLeft | Self::BottomLeft => 0,
            Self::TopCenter | Self::Center | Self::BottomCenter => 1,
            Self::TopRight | Self::CenterRight | Self::BottomRight => 2,
        }
    }

    /// Returns vertical alignment factor (`0` = top, `1` = center, `2` = bottom).
    pub const fn vert(self) -> u8 {
        match self {
            Self::TopLeft | Self::TopCenter | Self::TopRight => 0,
            Self::CenterLeft | Self::Center | Self::CenterRight => 1,
            Self::BottomLeft | Self::BottomCenter | Self::BottomRight => 2,
        }
    }
}

/// Child layout mode inside a container node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UiLayoutMode {
    /// Each child is anchored independently inside the parent content box.
    #[default]
    Stack,
    /// Children flow left-to-right separated by `spacing`.
    Row,
    /// Children flow top-to-bottom separated by `spacing`.
    Column,
}

/// Margin or padding insets in reference pixels (`v` or `[top, right, bottom, left]`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum UiInsets {
    All(f64),
    Sides([f64; 4]),
}

impl Default for UiInsets {
    fn default() -> Self {
        Self::All(0.0)
    }
}

impl UiInsets {
    /// Expands to `[top, right, bottom, left]`.
    pub fn to_sides(self) -> [f64; 4] {
        match self {
            Self::All(v) => [v, v, v, v],
            Self::Sides(s) => s,
        }
    }

    pub fn is_zero(&self) -> bool {
        self.to_sides() == [0.0, 0.0, 0.0, 0.0]
    }
}

/// Variable equality condition controlling visibility or conditional text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UiVarCondition {
    /// Global game variable name (must exist in `game.rules.variables`).
    pub variable: String,
    /// Scalar value to compare for equality.
    pub equals: GameValue,
}

impl UiVarCondition {
    /// Evaluates equality against current runtime variable values.
    pub fn evaluate(&self, variables: &BTreeMap<String, GameValue>) -> bool {
        let Some(actual) = variables.get(&self.variable) else {
            return false;
        };
        game_values_equal(actual, &self.equals)
    }
}

/// Conditional text binding selecting `text` when `variable == equals`, else `else_text`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UiConditionalText {
    /// Global game variable name (must exist in `game.rules.variables`).
    pub variable: String,
    /// Scalar value to compare for equality.
    pub equals: GameValue,
    /// Text template shown when the condition matches.
    pub text: String,
    /// Optional fallback text template when the condition does not match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub else_text: Option<String>,
}

impl UiConditionalText {
    /// Selects the winning template string for the current runtime variables.
    pub fn select(&self, variables: &BTreeMap<String, GameValue>) -> Option<&str> {
        let matched = variables
            .get(&self.variable)
            .is_some_and(|actual| game_values_equal(actual, &self.equals));
        if matched {
            Some(&self.text)
        } else {
            self.else_text.as_deref()
        }
    }
}

fn game_values_equal(a: &GameValue, b: &GameValue) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => (x - y).abs() <= 1e-12,
        _ => a == b,
    }
}

/// One node in a declarative UI tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UiNode {
    /// Unique node identifier within the document (`1..=128` of `[A-Za-z0-9_-]`).
    pub id: String,
    /// Node kind: `panel`, `text`, `image`, `button`, or `bar`.
    pub kind: String,
    /// Anchor position inside the parent content box. Defaults to `top_left`.
    #[serde(default)]
    pub anchor: UiAnchor,
    /// Horizontal offset from anchored position in reference pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    /// Vertical offset from anchored position in reference pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    /// Optional explicit width in reference pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    /// Optional explicit height in reference pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f64>,
    /// Outer margin (`v` or `[top, right, bottom, left]`) in reference pixels.
    #[serde(default, skip_serializing_if = "UiInsets::is_zero")]
    pub margin: UiInsets,
    /// Inner padding (`v` or `[top, right, bottom, left]`) in reference pixels.
    #[serde(default, skip_serializing_if = "UiInsets::is_zero")]
    pub padding: UiInsets,
    /// Child layout mode (`stack`, `row`, or `column`).
    #[serde(default)]
    pub layout: UiLayoutMode,
    /// Gap between adjacent children in `row` or `column` layout (reference pixels).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub spacing: f64,
    /// Whether this node (and its subtree) is visible. Defaults to `true`.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub visible: bool,
    /// Whether this node (and its subtree) accepts interaction. Defaults to `true`.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub enabled: bool,
    /// Optional variable equality condition controlling visibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_if: Option<UiVarCondition>,
    /// Fill/text/tint color as RGBA floats in `0.0..=1.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<[f64; 4]>,
    /// Track background color for `bar` nodes as RGBA floats in `0.0..=1.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_color: Option<[f64; 4]>,
    /// Text template supporting `{variable}` placeholders (`{{` / `}}` escape braces).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Conditional text binding overriding `text`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_if: Option<UiConditionalText>,
    /// Font size in reference pixels (default `24.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size: Option<f64>,
    /// Project image asset ID (for `image` nodes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Static bar fill value (for `bar` nodes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    /// Global game variable name driving `bar` fill value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_variable: Option<String>,
    /// Maximum bar value (divisor for fill ratio). Defaults to `1.0`.
    #[serde(default = "default_one")]
    pub max_value: f64,
    /// Game event emitted when a `button` is pressed via `ui.press`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_press: Option<String>,
    /// Optional JSON payload (`<= 4 KiB`) attached to `on_press`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_press_payload: Option<Value>,
    /// Ordered child nodes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<UiNode>,
}

impl UiNode {
    /// Minimal valid node with defaults.
    pub fn new(id: impl Into<String>, kind: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: kind.into(),
            anchor: UiAnchor::default(),
            x: None,
            y: None,
            width: None,
            height: None,
            margin: UiInsets::default(),
            padding: UiInsets::default(),
            layout: UiLayoutMode::default(),
            spacing: 0.0,
            visible: true,
            enabled: true,
            visible_if: None,
            color: None,
            background_color: None,
            text: None,
            text_if: None,
            font_size: None,
            image: None,
            value: None,
            value_variable: None,
            max_value: 1.0,
            on_press: None,
            on_press_payload: None,
            children: Vec::new(),
        }
    }
}

/// Declarative UI document stored in `game.ui_documents.<id>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UiDocument {
    /// Root node of the UI tree (depth 1).
    pub root: UiNode,
}

/// Extracts `{variable}` placeholder names from a template string.
/// Escaped `{{` and `}}` produce literal braces and are ignored.
pub fn extract_template_vars(template: &str, path: &str) -> Result<Vec<String>> {
    let mut vars = Vec::new();
    let mut chars = template.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                if chars.peek() == Some(&'{') {
                    chars.next();
                    continue;
                }
                let mut name = String::new();
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '}' {
                        closed = true;
                        break;
                    }
                    name.push(c);
                }
                if !closed {
                    return Err(Error::new(
                        Code::InputInvalid,
                        path,
                        format!("unclosed '{{' in text template {}", quoted(template)),
                    ));
                }
                if name.trim().is_empty() {
                    return Err(Error::new(
                        Code::InputInvalid,
                        path,
                        format!(
                            "empty placeholder '{{}}' in text template {}",
                            quoted(template)
                        ),
                    ));
                }
                vars.push(name);
            }
            '}' => {
                if chars.peek() == Some(&'}') {
                    chars.next();
                } else {
                    return Err(Error::new(
                        Code::InputInvalid,
                        path,
                        format!("unmatched '}}' in text template {}", quoted(template)),
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(vars)
}

/// Formats a text template by substituting `{variable}` placeholders from `variables`.
pub fn format_template(template: &str, variables: &BTreeMap<String, GameValue>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut chars = template.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                if chars.peek() == Some(&'{') {
                    chars.next();
                    out.push('{');
                    continue;
                }
                let mut name = String::new();
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '}' {
                        closed = true;
                        break;
                    }
                    name.push(c);
                }
                if !closed {
                    out.push('{');
                    out.push_str(&name);
                } else if let Some(val) = variables.get(&name) {
                    push_game_value(&mut out, val);
                } else {
                    out.push('{');
                    out.push_str(&name);
                    out.push('}');
                }
            }
            '}' => {
                if chars.peek() == Some(&'}') {
                    chars.next();
                }
                out.push('}');
            }
            other => out.push(other),
        }
    }
    out
}

fn push_game_value(out: &mut String, value: &GameValue) {
    match value {
        GameValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        GameValue::Int(i) => {
            use std::fmt::Write;
            let _ = write!(out, "{i}");
        }
        GameValue::Float(f) => {
            use std::fmt::Write;
            let norm = if *f == 0.0 { 0.0 } else { *f };
            let _ = write!(out, "{norm}");
        }
        GameValue::Text(s) => out.push_str(s),
    }
}

/// Validates viewport dimensions strictly before allocating any image buffer.
pub fn check_ui_viewport(width: u32, height: u32) -> Result<()> {
    if !(MIN_UI_SIZE..=MAX_UI_SIZE).contains(&width) {
        return Err(Error::new(
            Code::UiInvalidSize,
            "/width",
            format!("UI width {width} is outside {MIN_UI_SIZE}..={MAX_UI_SIZE}"),
        )
        .hint(format!("use width in {MIN_UI_SIZE}..={MAX_UI_SIZE}")));
    }
    if !(MIN_UI_SIZE..=MAX_UI_SIZE).contains(&height) {
        return Err(Error::new(
            Code::UiInvalidSize,
            "/height",
            format!("UI height {height} is outside {MIN_UI_SIZE}..={MAX_UI_SIZE}"),
        )
        .hint(format!("use height in {MIN_UI_SIZE}..={MAX_UI_SIZE}")));
    }
    Ok(())
}

/// Validates a UI document: depth `<= 32`, total nodes `<= 2_000`, unique IDs, known node kinds,
/// valid numeric/color bounds, valid image asset IDs, and known variable bindings.
pub fn validate_ui_document(
    doc: &UiDocument,
    variables: &BTreeMap<String, GameValue>,
    images: &BTreeMap<String, ImageAsset>,
    root_path: &str,
) -> Result<usize> {
    let mut seen_ids = BTreeSet::new();
    let mut count = 0usize;
    let start_path = if root_path.is_empty() {
        "/root".to_owned()
    } else {
        format!("{root_path}/root")
    };
    validate_node(
        &doc.root,
        1,
        &mut count,
        &mut seen_ids,
        variables,
        images,
        &start_path,
    )?;
    Ok(count)
}

fn check_color(color: &[f64; 4], path: &str) -> Result<()> {
    for (i, c) in color.iter().enumerate() {
        if !c.is_finite() || !(0.0..=1.0).contains(c) {
            return Err(Error::new(
                Code::InputInvalid,
                format!("{path}/{i}"),
                format!("UI color channel {c} must be finite in 0.0..=1.0"),
            ));
        }
    }
    Ok(())
}

fn check_var_exists(name: &str, variables: &BTreeMap<String, GameValue>, path: &str) -> Result<()> {
    if !variables.contains_key(name) {
        return Err(Error::new(
            Code::UiUnknownVariable,
            path,
            format!(
                "UI binding references unknown game variable {}",
                quoted(name)
            ),
        )
        .hint("declare the variable with game.set_component --component variable"));
    }
    Ok(())
}

fn validate_node(
    node: &UiNode,
    depth: usize,
    count: &mut usize,
    seen_ids: &mut BTreeSet<String>,
    variables: &BTreeMap<String, GameValue>,
    images: &BTreeMap<String, ImageAsset>,
    path: &str,
) -> Result<()> {
    if depth > MAX_UI_DEPTH {
        return Err(Error::new(
            Code::UiTooDeep,
            path,
            format!(
                "UI node {} is at depth {depth}, exceeding maximum depth {MAX_UI_DEPTH}",
                quoted(&node.id)
            ),
        )
        .hint(format!("keep UI nesting depth at most {MAX_UI_DEPTH}")));
    }
    *count += 1;
    if *count > MAX_UI_NODES {
        return Err(Error::new(
            Code::LimitExceeded,
            path,
            format!("UI document exceeds maximum of {MAX_UI_NODES} nodes"),
        )
        .hint(format!("reduce node count to at most {MAX_UI_NODES}")));
    }
    if !valid_id(&node.id) {
        return Err(Error::new(
            Code::InputInvalid,
            format!("{path}/id"),
            format!("{} is not a valid UI node ID", quoted(&node.id)),
        )
        .hint("use 1 to 128 of A-Z a-z 0-9 _ -"));
    }
    if !seen_ids.insert(node.id.clone()) {
        return Err(Error::new(
            Code::UiDuplicateId,
            format!("{path}/id"),
            format!("duplicate UI node ID {}", quoted(&node.id)),
        )
        .hint("give every node in the UI document a unique ID"));
    }
    if !UI_NODE_KINDS.contains(&node.kind.as_str()) {
        return Err(Error::new(
            Code::UiUnknownNode,
            format!("{path}/kind"),
            format!("unknown UI node kind {}", quoted(&node.kind)),
        )
        .hint("use one of: panel, text, image, button, bar"));
    }
    for (field, val) in [("x", node.x), ("y", node.y)] {
        if let Some(v) = val {
            if !v.is_finite() || v.abs() > MAX_UI_EXTENT {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("{path}/{field}"),
                    format!("UI {field} must be finite within +-{MAX_UI_EXTENT}"),
                ));
            }
        }
    }
    for (field, val) in [("width", node.width), ("height", node.height)] {
        if let Some(v) = val {
            if !v.is_finite() || !(0.0..=MAX_UI_EXTENT).contains(&v) {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("{path}/{field}"),
                    format!("UI {field} must be finite in 0..={MAX_UI_EXTENT}"),
                ));
            }
        }
    }
    for (field, insets) in [("margin", node.margin), ("padding", node.padding)] {
        for (i, v) in insets.to_sides().iter().enumerate() {
            if !v.is_finite() || !(0.0..=MAX_UI_EXTENT).contains(v) {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("{path}/{field}/{i}"),
                    format!("UI {field} must be finite in 0..={MAX_UI_EXTENT}"),
                ));
            }
        }
    }
    if !node.spacing.is_finite() || !(0.0..=MAX_UI_EXTENT).contains(&node.spacing) {
        return Err(Error::new(
            Code::InputInvalid,
            format!("{path}/spacing"),
            format!("UI spacing must be finite in 0..={MAX_UI_EXTENT}"),
        ));
    }
    if let Some(fs) = node.font_size {
        if !fs.is_finite() || fs <= 0.0 || fs > MAX_UI_FONT_SIZE {
            return Err(Error::new(
                Code::InputInvalid,
                format!("{path}/font_size"),
                format!("UI font_size must be finite in (0, {MAX_UI_FONT_SIZE}]"),
            ));
        }
    }
    if let Some(c) = &node.color {
        check_color(c, &format!("{path}/color"))?;
    }
    if let Some(c) = &node.background_color {
        check_color(c, &format!("{path}/background_color"))?;
    }
    if !node.max_value.is_finite() || node.max_value <= 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            format!("{path}/max_value"),
            "UI max_value must be finite and greater than 0",
        ));
    }
    if let Some(v) = node.value {
        if !v.is_finite() {
            return Err(Error::new(
                Code::InputInvalid,
                format!("{path}/value"),
                "UI value must be finite",
            ));
        }
    }
    if let Some(var) = &node.value_variable {
        check_var_exists(var, variables, &format!("{path}/value_variable"))?;
    }
    if let Some(cond) = &node.visible_if {
        check_var_exists(
            &cond.variable,
            variables,
            &format!("{path}/visible_if/variable"),
        )?;
    }
    if let Some(txt) = &node.text {
        let tpath = format!("{path}/text");
        for var in extract_template_vars(txt, &tpath)? {
            check_var_exists(&var, variables, &tpath)?;
        }
    }
    if let Some(cond) = &node.text_if {
        check_var_exists(
            &cond.variable,
            variables,
            &format!("{path}/text_if/variable"),
        )?;
        let tpath = format!("{path}/text_if/text");
        for var in extract_template_vars(&cond.text, &tpath)? {
            check_var_exists(&var, variables, &tpath)?;
        }
        if let Some(else_txt) = &cond.else_text {
            let epath = format!("{path}/text_if/else_text");
            for var in extract_template_vars(else_txt, &epath)? {
                check_var_exists(&var, variables, &epath)?;
            }
        }
    }
    if let Some(img_id) = &node.image {
        if !images.contains_key(img_id) {
            return Err(Error::new(
                Code::PaintImageNotFound,
                format!("{path}/image"),
                format!("UI image asset {} does not exist", quoted(img_id)),
            )
            .hint("create the image with paint.image_create first"));
        }
    }
    if let Some(ev) = &node.on_press {
        if ev.trim().is_empty() {
            return Err(Error::new(
                Code::InputInvalid,
                format!("{path}/on_press"),
                "UI button on_press event name must not be empty",
            ));
        }
    }
    if let Some(payload) = &node.on_press_payload {
        let len = serde_json::to_vec(payload).map_or(usize::MAX, |b| b.len());
        if len > MAX_EVENT_PAYLOAD_BYTES {
            return Err(Error::new(
                Code::LimitExceeded,
                format!("{path}/on_press_payload"),
                format!(
                    "on_press_payload ({len} bytes) exceeds limit of {MAX_EVENT_PAYLOAD_BYTES} bytes"
                ),
            ));
        }
    }
    for (idx, child) in node.children.iter().enumerate() {
        validate_node(
            child,
            depth + 1,
            count,
            seen_ids,
            variables,
            images,
            &format!("{path}/children/{idx}"),
        )?;
    }
    Ok(())
}
