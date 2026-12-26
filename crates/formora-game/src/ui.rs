//! Declarative UI layout evaluation, button press resolution, and CPU RGBA8 PNG rasterizer (#180).
use crate::ttf::TtfFont;
use crate::ui_font::{
    CELL_ADVANCE, CELL_HEIGHT, GLYPH_HEIGHT, GLYPH_WIDTH, TOFU_GLYPH, ascii_glyph, has_ascii_glyph,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::game::{GameValue, normalize_f64};
use formora_core::image::encode_rgba8_png;
use formora_core::operation::Result;
use formora_core::ui::{
    DEFAULT_UI_FONT_SIZE, UI_REF_HEIGHT, UiDocument, UiLayoutMode, UiNode, check_ui_viewport,
    format_template,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const DEFAULT_PANEL_COLOR: [f64; 4] = [0.0, 0.0, 0.0, 0.0];
const DEFAULT_BUTTON_COLOR: [f64; 4] = [0.22, 0.28, 0.36, 1.0];
const DEFAULT_BUTTON_DISABLED_COLOR: [f64; 4] = [0.18, 0.18, 0.2, 0.7];
const DEFAULT_TEXT_COLOR: [f64; 4] = [1.0, 1.0, 1.0, 1.0];
const DEFAULT_BAR_BG: [f64; 4] = [0.15, 0.15, 0.18, 0.9];
const DEFAULT_BAR_FILL: [f64; 4] = [0.2, 0.8, 0.3, 1.0];
const DEFAULT_IMAGE_TINT: [f64; 4] = [1.0, 1.0, 1.0, 1.0];

/// Computed layout entry for a single UI node in viewport pixel coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ComputedUiNode {
    /// Node ID.
    pub id: String,
    /// Node kind (`panel`, `text`, `image`, `button`, or `bar`).
    pub kind: String,
    /// Computed rectangle `[x, y, width, height]` in viewport pixels.
    pub rect: [f64; 4],
    /// Effective visibility after ancestor propagation and `visible_if`.
    pub visible: bool,
    /// Effective enabled state after ancestor propagation.
    pub enabled: bool,
    /// Resolved text string (with `{var}` substitutions and `text_if`), when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Computed bar fill ratio in `0.0..=1.0`, for `bar` nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_ratio: Option<f64>,
    /// Computed font size in viewport pixels, when node carries text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size_px: Option<f64>,
}

/// Complete result of evaluating a UI document layout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UiLayoutResult {
    /// UI document ID.
    pub id: String,
    /// Viewport width in pixels.
    pub width: u32,
    /// Viewport height in pixels.
    pub height: u32,
    /// Height-proportional scale factor (`height / 1080.0`).
    pub scale: f64,
    /// Simulation tick at which variables were evaluated.
    pub at_tick: u64,
    /// All nodes in deterministic pre-order.
    pub nodes: Vec<ComputedUiNode>,
    /// Unique characters absent from the active font (triggers `ui.missing_glyph` warning).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_glyphs: Vec<char>,
}

/// Resolved drawable metadata paired with a computed layout node.
struct DrawNode<'a> {
    node: &'a UiNode,
    computed: ComputedUiNode,
}

/// Evaluates layout for `doc` at `width x height` and collects any missing glyphs for `font`.
pub fn compute_layout(
    doc_id: &str,
    doc: &UiDocument,
    width: u32,
    height: u32,
    at_tick: u64,
    variables: &BTreeMap<String, GameValue>,
    font: Option<&TtfFont>,
) -> Result<UiLayoutResult> {
    check_ui_viewport(width, height)?;
    let scale = f64::from(height) / UI_REF_HEIGHT;
    let mut draw_nodes = Vec::new();
    let mut missing = BTreeSet::new();
    layout_node(
        &doc.root,
        [0.0, 0.0, f64::from(width), f64::from(height)],
        scale,
        true,
        true,
        variables,
        font,
        None,
        &mut draw_nodes,
        &mut missing,
    );
    Ok(UiLayoutResult {
        id: doc_id.to_owned(),
        width,
        height,
        scale: normalize_f64(scale),
        at_tick,
        nodes: draw_nodes.into_iter().map(|d| d.computed).collect(),
        missing_glyphs: missing.into_iter().collect(),
    })
}

/// Resolves text template / conditional text for `node`.
fn resolve_node_text(node: &UiNode, variables: &BTreeMap<String, GameValue>) -> Option<String> {
    if let Some(cond) = &node.text_if {
        if let Some(selected) = cond.select(variables) {
            return Some(format_template(selected, variables));
        }
    }
    node.text
        .as_deref()
        .map(|tpl| format_template(tpl, variables))
}

fn resolve_bar_ratio(node: &UiNode, variables: &BTreeMap<String, GameValue>) -> Option<f64> {
    if node.kind != "bar" {
        return None;
    }
    let raw = if let Some(var) = &node.value_variable {
        variables
            .get(var)
            .and_then(|v| match v {
                GameValue::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
                other => other.as_f64(),
            })
            .unwrap_or(0.0)
    } else {
        node.value.unwrap_or(0.0)
    };
    let ratio = (raw / node.max_value).clamp(0.0, 1.0);
    Some(normalize_f64(ratio))
}

fn measure_text_ref(text: &str, font_size_ref: f64, font: Option<&TtfFont>) -> (f64, f64) {
    let lines: Vec<&str> = text.split('\n').collect();
    let line_count = lines.len().max(1) as f64;
    if let Some(ttf) = font {
        let mut max_w = 0.0_f64;
        for line in &lines {
            let w: f64 = line
                .chars()
                .map(|ch| ttf.advance_px(ch, font_size_ref))
                .sum();
            max_w = max_w.max(w);
        }
        (max_w, line_count * ttf.line_height_px(font_size_ref))
    } else {
        let max_chars = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0) as f64;
        let char_adv = font_size_ref * (CELL_ADVANCE as f64 / CELL_HEIGHT as f64);
        (max_chars * char_adv, line_count * font_size_ref)
    }
}

fn node_size_ref(
    node: &UiNode,
    variables: &BTreeMap<String, GameValue>,
    font: Option<&TtfFont>,
) -> (f64, f64) {
    if let (Some(w), Some(h)) = (node.width, node.height) {
        return (w, h);
    }
    let font_size = node.font_size.unwrap_or(DEFAULT_UI_FONT_SIZE);
    let (auto_w, auto_h) = match node.kind.as_str() {
        "text" => {
            if let Some(txt) = resolve_node_text(node, variables) {
                measure_text_ref(&txt, font_size, font)
            } else {
                (0.0, font_size)
            }
        }
        "bar" => (200.0, 24.0),
        _ if !node.children.is_empty() => {
            let [pt, pr, pb, pl] = node.padding.to_sides();
            let gap_total = node.spacing * (node.children.len().saturating_sub(1) as f64);
            match node.layout {
                UiLayoutMode::Row => {
                    let mut w = pl + pr + gap_total;
                    let mut max_h = 0.0_f64;
                    for child in &node.children {
                        let (cw, ch) = node_size_ref(child, variables, font);
                        let [cmt, cmr, cmb, cml] = child.margin.to_sides();
                        w += cml + cw + cmr;
                        max_h = max_h.max(cmt + ch + cmb);
                    }
                    (w, pt + pb + max_h)
                }
                UiLayoutMode::Column => {
                    let mut max_w = 0.0_f64;
                    let mut h = pt + pb + gap_total;
                    for child in &node.children {
                        let (cw, ch) = node_size_ref(child, variables, font);
                        let [cmt, cmr, cmb, cml] = child.margin.to_sides();
                        max_w = max_w.max(cml + cw + cmr);
                        h += cmt + ch + cmb;
                    }
                    (pl + pr + max_w, h)
                }
                UiLayoutMode::Stack => {
                    let mut max_w = 0.0_f64;
                    let mut max_h = 0.0_f64;
                    for child in &node.children {
                        let (cw, ch) = node_size_ref(child, variables, font);
                        let [cmt, cmr, cmb, cml] = child.margin.to_sides();
                        max_w = max_w.max(cml + cw + cmr);
                        max_h = max_h.max(cmt + ch + cmb);
                    }
                    (pl + pr + max_w, pt + pb + max_h)
                }
            }
        }
        _ => (200.0, 40.0),
    };
    (node.width.unwrap_or(auto_w), node.height.unwrap_or(auto_h))
}

#[allow(clippy::too_many_arguments)]
fn layout_node<'a>(
    node: &'a UiNode,
    parent_content: [f64; 4],
    scale: f64,
    parent_visible: bool,
    parent_enabled: bool,
    variables: &BTreeMap<String, GameValue>,
    font: Option<&TtfFont>,
    override_xy: Option<(f64, f64)>,
    out: &mut Vec<DrawNode<'a>>,
    missing_glyphs: &mut BTreeSet<char>,
) {
    let [cx, cy, cw, ch] = parent_content;
    let [mt, mr, mb, ml] = node.margin.to_sides().map(|v| v * scale);
    let ox = node.x.unwrap_or(0.0) * scale;
    let oy = node.y.unwrap_or(0.0) * scale;
    let (rw, rh) = node_size_ref(node, variables, font);
    let nw = rw * scale;
    let nh = rh * scale;

    let (x, y) = if let Some((px, py)) = override_xy {
        (px, py)
    } else {
        let ax = match node.anchor.horiz() {
            0 => cx + ml + ox,
            1 => cx + (cw - nw) * 0.5 + ox,
            _ => cx + cw - mr - nw + ox,
        };
        let ay = match node.anchor.vert() {
            0 => cy + mt + oy,
            1 => cy + (ch - nh) * 0.5 + oy,
            _ => cy + ch - mb - nh + oy,
        };
        (ax, ay)
    };

    let cond_visible = node
        .visible_if
        .as_ref()
        .is_none_or(|c| c.evaluate(variables));
    let visible = parent_visible && node.visible && cond_visible;
    let enabled = parent_enabled && node.enabled;
    let text = resolve_node_text(node, variables);
    if let Some(txt) = &text {
        for ch in txt.chars() {
            let present = match font {
                Some(ttf) => ttf.has_glyph(ch),
                None => has_ascii_glyph(ch),
            };
            if !present {
                missing_glyphs.insert(ch);
            }
        }
    }
    let font_size_px = text
        .as_ref()
        .map(|_| normalize_f64(node.font_size.unwrap_or(DEFAULT_UI_FONT_SIZE) * scale));
    let value_ratio = resolve_bar_ratio(node, variables);

    let rect = [
        normalize_f64(x),
        normalize_f64(y),
        normalize_f64(nw),
        normalize_f64(nh),
    ];
    out.push(DrawNode {
        node,
        computed: ComputedUiNode {
            id: node.id.clone(),
            kind: node.kind.clone(),
            rect,
            visible,
            enabled,
            text,
            value_ratio,
            font_size_px,
        },
    });

    let [pt, pr, pb, pl] = node.padding.to_sides().map(|v| v * scale);
    let content = [
        x + pl,
        y + pt,
        (nw - pl - pr).max(0.0),
        (nh - pt - pb).max(0.0),
    ];
    let spacing = node.spacing * scale;

    match node.layout {
        UiLayoutMode::Stack => {
            for child in &node.children {
                layout_node(
                    child,
                    content,
                    scale,
                    visible,
                    enabled,
                    variables,
                    font,
                    None,
                    out,
                    missing_glyphs,
                );
            }
        }
        UiLayoutMode::Row => {
            let mut cursor_x = content[0];
            for child in &node.children {
                let [cmt, cmr, cmb, cml] = child.margin.to_sides().map(|v| v * scale);
                let (crw, crh) = node_size_ref(child, variables, font);
                let cnw = crw * scale;
                let cnh = crh * scale;
                let cox = child.x.unwrap_or(0.0) * scale;
                let coy = child.y.unwrap_or(0.0) * scale;
                let child_x = cursor_x + cml + cox;
                let child_y = match child.anchor.vert() {
                    0 => content[1] + cmt + coy,
                    1 => content[1] + (content[3] - cnh) * 0.5 + coy,
                    _ => content[1] + content[3] - cmb - cnh + coy,
                };
                layout_node(
                    child,
                    content,
                    scale,
                    visible,
                    enabled,
                    variables,
                    font,
                    Some((child_x, child_y)),
                    out,
                    missing_glyphs,
                );
                cursor_x += cml + cnw + cmr + spacing;
            }
        }
        UiLayoutMode::Column => {
            let mut cursor_y = content[1];
            for child in &node.children {
                let [cmt, cmr, cmb, cml] = child.margin.to_sides().map(|v| v * scale);
                let (crw, crh) = node_size_ref(child, variables, font);
                let cnw = crw * scale;
                let cnh = crh * scale;
                let cox = child.x.unwrap_or(0.0) * scale;
                let coy = child.y.unwrap_or(0.0) * scale;
                let child_x = match child.anchor.horiz() {
                    0 => content[0] + cml + cox,
                    1 => content[0] + (content[2] - cnw) * 0.5 + cox,
                    _ => content[0] + content[2] - cmr - cnw + cox,
                };
                let child_y = cursor_y + cmt + coy;
                layout_node(
                    child,
                    content,
                    scale,
                    visible,
                    enabled,
                    variables,
                    font,
                    Some((child_x, child_y)),
                    out,
                    missing_glyphs,
                );
                cursor_y += cmt + cnh + cmb + spacing;
            }
        }
    }
}

/// Resolves a `ui.press` input event target against `ui_documents` and `variables`.
///
/// Returns `Ok(Some((event_name, node_id, payload)))` if the button emits an event,
/// `Ok(None)` if an active enabled button has no `on_press`,
/// `Err(Code::UiUnknownNode)` if the UI document or node is absent, or
/// `Err(Code::UiNotInteractable)` if the node is hidden, disabled, or not a button.
pub fn resolve_ui_press(
    ui_documents: &BTreeMap<String, UiDocument>,
    variables: &BTreeMap<String, GameValue>,
    ui_id: Option<&str>,
    node_id: &str,
) -> Result<Option<(String, String, Value)>> {
    let found = if let Some(uid) = ui_id {
        let Some(doc) = ui_documents.get(uid) else {
            return Err(Error::new(
                Code::UiUnknownNode,
                "/input_log",
                format!("UI document {} does not exist", quoted(uid)),
            ));
        };
        find_node_with_state(&doc.root, node_id, true, true, variables)
    } else {
        ui_documents
            .values()
            .find_map(|doc| find_node_with_state(&doc.root, node_id, true, true, variables))
    };

    let Some((node, effective_visible, effective_enabled)) = found else {
        return Err(Error::new(
            Code::UiUnknownNode,
            "/input_log",
            format!("UI node {} does not exist", quoted(node_id)),
        ));
    };

    if node.kind != "button" || !effective_visible || !effective_enabled {
        return Err(Error::new(
            Code::UiNotInteractable,
            "/input_log",
            format!(
                "UI node {} is not interactable (kind={}, visible={}, enabled={})",
                quoted(node_id),
                node.kind,
                effective_visible,
                effective_enabled
            ),
        ));
    }

    Ok(node.on_press.as_ref().map(|ev| {
        (
            ev.clone(),
            node.id.clone(),
            node.on_press_payload.clone().unwrap_or(Value::Null),
        )
    }))
}

fn find_node_with_state<'a>(
    node: &'a UiNode,
    target_id: &str,
    parent_visible: bool,
    parent_enabled: bool,
    variables: &BTreeMap<String, GameValue>,
) -> Option<(&'a UiNode, bool, bool)> {
    let cond_visible = node
        .visible_if
        .as_ref()
        .is_none_or(|c| c.evaluate(variables));
    let visible = parent_visible && node.visible && cond_visible;
    let enabled = parent_enabled && node.enabled;
    if node.id == target_id {
        return Some((node, visible, enabled));
    }
    for child in &node.children {
        if let Some(hit) = find_node_with_state(child, target_id, visible, enabled, variables) {
            return Some(hit);
        }
    }
    None
}

/// Decoded RGBA8 image passed into the CPU UI renderer.
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Converts normalized `[0.0..=1.0]` RGBA floats directly to 8-bit sRGB RGBA.
fn color_to_u8(color: [f64; 4]) -> [u8; 4] {
    [
        libm::round(color[0].clamp(0.0, 1.0) * 255.0) as u8,
        libm::round(color[1].clamp(0.0, 1.0) * 255.0) as u8,
        libm::round(color[2].clamp(0.0, 1.0) * 255.0) as u8,
        libm::round(color[3].clamp(0.0, 1.0) * 255.0) as u8,
    ]
}

/// Porter-Duff `source-over` blending of straight-alpha 8-bit RGBA `src` onto `dst`.
fn blend_pixel(dst: &mut [u8], src: [u8; 4]) {
    let sa = src[3];
    if sa == 0 {
        return;
    }
    if sa == 255 || dst[3] == 0 {
        dst[0] = src[0];
        dst[1] = src[1];
        dst[2] = src[2];
        dst[3] = sa;
        return;
    }
    let saf = f64::from(sa) / 255.0;
    let daf = f64::from(dst[3]) / 255.0;
    let out_a = saf + daf * (1.0 - saf);
    if out_a <= 1e-12 {
        dst.copy_from_slice(&[0, 0, 0, 0]);
        return;
    }
    for c in 0..3 {
        let sc = f64::from(src[c]) / 255.0;
        let dc = f64::from(dst[c]) / 255.0;
        let out_c = (sc * saf + dc * daf * (1.0 - saf)) / out_a;
        dst[c] = libm::round((out_c * 255.0).clamp(0.0, 255.0)) as u8;
    }
    dst[3] = libm::round((out_a * 255.0).clamp(0.0, 255.0)) as u8;
}

/// Fills `[rect.x, rect.x + rect.w) x [rect.y, rect.y + rect.h)` using pixel-center coverage.
fn fill_rect(canvas: &mut [u8], width: u32, height: u32, rect: [f64; 4], color: [u8; 4]) {
    if color[3] == 0 || rect[2] <= 0.0 || rect[3] <= 0.0 {
        return;
    }
    let [rx, ry, rw, rh] = rect;
    let x0 = libm::floor(rx - 0.5).max(0.0) as isize;
    let y0 = libm::floor(ry - 0.5).max(0.0) as isize;
    let x1 = libm::ceil(rx + rw - 0.5).min(f64::from(width)).max(0.0) as isize;
    let y1 = libm::ceil(ry + rh - 0.5).min(f64::from(height)).max(0.0) as isize;
    let w = width as usize;
    for py in y0..y1 {
        let cy = py as f64 + 0.5;
        if cy < ry || cy >= ry + rh {
            continue;
        }
        let row = (py as usize) * w;
        for px in x0..x1 {
            let cx = px as f64 + 0.5;
            if cx < rx || cx >= rx + rw {
                continue;
            }
            let idx = (row + px as usize) * 4;
            blend_pixel(&mut canvas[idx..idx + 4], color);
        }
    }
}

fn draw_image(
    canvas: &mut [u8],
    width: u32,
    height: u32,
    rect: [f64; 4],
    img: &DecodedImage,
    tint: [u8; 4],
) {
    if img.width == 0 || img.height == 0 || rect[2] <= 0.0 || rect[3] <= 0.0 || tint[3] == 0 {
        return;
    }
    let [rx, ry, rw, rh] = rect;
    let x0 = libm::floor(rx - 0.5).max(0.0) as isize;
    let y0 = libm::floor(ry - 0.5).max(0.0) as isize;
    let x1 = libm::ceil(rx + rw - 0.5).min(f64::from(width)).max(0.0) as isize;
    let y1 = libm::ceil(ry + rh - 0.5).min(f64::from(height)).max(0.0) as isize;
    let w = width as usize;
    for py in y0..y1 {
        let cy = py as f64 + 0.5;
        if cy < ry || cy >= ry + rh {
            continue;
        }
        let v = ((cy - ry) / rh).clamp(0.0, 0.999_999);
        let sy = (v * f64::from(img.height)) as usize;
        let row = (py as usize) * w;
        for px in x0..x1 {
            let cx = px as f64 + 0.5;
            if cx < rx || cx >= rx + rw {
                continue;
            }
            let u = ((cx - rx) / rw).clamp(0.0, 0.999_999);
            let sx = (u * f64::from(img.width)) as usize;
            let s_idx = (sy * (img.width as usize) + sx) * 4;
            let sr = ((u32::from(img.pixels[s_idx]) * u32::from(tint[0])) / 255) as u8;
            let sg = ((u32::from(img.pixels[s_idx + 1]) * u32::from(tint[1])) / 255) as u8;
            let sb = ((u32::from(img.pixels[s_idx + 2]) * u32::from(tint[2])) / 255) as u8;
            let sa = ((u32::from(img.pixels[s_idx + 3]) * u32::from(tint[3])) / 255) as u8;
            let idx = (row + px as usize) * 4;
            blend_pixel(&mut canvas[idx..idx + 4], [sr, sg, sb, sa]);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_bitmap_glyph(
    canvas: &mut [u8],
    width: u32,
    height: u32,
    x: f64,
    y: f64,
    unit_px: f64,
    glyph: [u8; 7],
    color: [u8; 4],
) {
    for (row_idx, row_bits) in glyph.iter().enumerate() {
        for col_idx in 0..GLYPH_WIDTH {
            let bit = (row_bits >> (GLYPH_WIDTH - 1 - col_idx)) & 1;
            if bit != 0 {
                let gx = x + (col_idx as f64) * unit_px;
                let gy = y + (row_idx as f64) * unit_px;
                fill_rect(canvas, width, height, [gx, gy, unit_px, unit_px], color);
            }
        }
    }
    let _ = GLYPH_HEIGHT;
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    canvas: &mut [u8],
    width: u32,
    height: u32,
    rect: [f64; 4],
    text: &str,
    font_size_px: f64,
    color: [u8; 4],
    font: Option<&TtfFont>,
    center: bool,
) {
    if text.is_empty() || font_size_px <= 0.0 || color[3] == 0 {
        return;
    }
    let unit_px = font_size_px / (CELL_HEIGHT as f64);
    let lines: Vec<&str> = text.split('\n').collect();
    let line_h = font.map_or(font_size_px, |f| f.line_height_px(font_size_px));
    let total_h = (lines.len() as f64) * line_h;
    let mut pen_y = if center {
        rect[1] + (rect[3] - total_h) * 0.5
    } else {
        rect[1]
    };

    for line in lines {
        let line_w = if let Some(ttf) = font {
            line.chars()
                .map(|c| ttf.advance_px(c, font_size_px))
                .sum::<f64>()
        } else {
            (line.chars().count() as f64) * (CELL_ADVANCE as f64) * unit_px
        };
        let mut pen_x = if center {
            rect[0] + (rect[2] - line_w) * 0.5
        } else {
            rect[0]
        };

        for ch in line.chars() {
            if ch == '\r' {
                continue;
            }
            if ch == '\t' {
                let space_adv = font.map_or((CELL_ADVANCE as f64) * unit_px, |f| {
                    f.advance_px(' ', font_size_px)
                });
                pen_x += space_adv * 4.0;
                continue;
            }
            if let Some(ttf) = font {
                if let Some(glyph) = ttf.rasterize(ch, font_size_px) {
                    let gx0 = libm::round(pen_x + glyph.offset_x) as isize;
                    let gy0 = libm::round(pen_y + glyph.offset_y) as isize;
                    let cw = width as usize;
                    for gy in 0..glyph.height {
                        let py = gy0 + gy as isize;
                        if py < 0 || py >= height as isize {
                            continue;
                        }
                        for gx in 0..glyph.width {
                            let px = gx0 + gx as isize;
                            if px < 0 || px >= width as isize {
                                continue;
                            }
                            let a = glyph.alpha[gy * glyph.width + gx];
                            if a == 0 {
                                continue;
                            }
                            let sa = ((u32::from(a) * u32::from(color[3])) / 255) as u8;
                            let idx = ((py as usize) * cw + (px as usize)) * 4;
                            blend_pixel(
                                &mut canvas[idx..idx + 4],
                                [color[0], color[1], color[2], sa],
                            );
                        }
                    }
                    pen_x += glyph.advance;
                } else {
                    draw_bitmap_glyph(
                        canvas, width, height, pen_x, pen_y, unit_px, TOFU_GLYPH, color,
                    );
                    pen_x += (CELL_ADVANCE as f64) * unit_px;
                }
            } else {
                let bitmap = ascii_glyph(ch).unwrap_or(TOFU_GLYPH);
                draw_bitmap_glyph(canvas, width, height, pen_x, pen_y, unit_px, bitmap, color);
                pen_x += (CELL_ADVANCE as f64) * unit_px;
            }
        }
        pen_y += line_h;
    }
}

/// Renders a UI document offscreen on the CPU into an RGBA8 pixel buffer and layout summary.
#[allow(clippy::too_many_arguments)]
pub fn render_ui_rgba8(
    doc_id: &str,
    doc: &UiDocument,
    width: u32,
    height: u32,
    at_tick: u64,
    variables: &BTreeMap<String, GameValue>,
    images: &BTreeMap<String, DecodedImage>,
    font: Option<&TtfFont>,
) -> Result<(UiLayoutResult, Vec<u8>)> {
    check_ui_viewport(width, height)?;
    let scale = f64::from(height) / UI_REF_HEIGHT;
    let mut draw_nodes = Vec::new();
    let mut missing = BTreeSet::new();
    layout_node(
        &doc.root,
        [0.0, 0.0, f64::from(width), f64::from(height)],
        scale,
        true,
        true,
        variables,
        font,
        None,
        &mut draw_nodes,
        &mut missing,
    );

    let buf_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| {
            Error::new(
                Code::UiInvalidSize,
                "",
                "UI framebuffer size overflows addressable memory",
            )
        })?;
    let mut canvas = vec![0u8; buf_len];

    for dn in &draw_nodes {
        if !dn.computed.visible {
            continue;
        }
        let rect = dn.computed.rect;
        match dn.node.kind.as_str() {
            "panel" => {
                let col = dn.node.color.unwrap_or(DEFAULT_PANEL_COLOR);
                fill_rect(&mut canvas, width, height, rect, color_to_u8(col));
            }
            "button" => {
                let default_col = if dn.computed.enabled {
                    DEFAULT_BUTTON_COLOR
                } else {
                    DEFAULT_BUTTON_DISABLED_COLOR
                };
                let col = dn.node.color.unwrap_or(default_col);
                fill_rect(&mut canvas, width, height, rect, color_to_u8(col));
                if let Some(txt) = &dn.computed.text {
                    let fs = dn
                        .computed
                        .font_size_px
                        .unwrap_or(DEFAULT_UI_FONT_SIZE * scale);
                    draw_text(
                        &mut canvas,
                        width,
                        height,
                        rect,
                        txt,
                        fs,
                        color_to_u8(DEFAULT_TEXT_COLOR),
                        font,
                        true,
                    );
                }
            }
            "bar" => {
                let bg = dn.node.background_color.unwrap_or(DEFAULT_BAR_BG);
                let fill = dn.node.color.unwrap_or(DEFAULT_BAR_FILL);
                fill_rect(&mut canvas, width, height, rect, color_to_u8(bg));
                let ratio = dn.computed.value_ratio.unwrap_or(0.0);
                let fill_rect_box = [rect[0], rect[1], rect[2] * ratio, rect[3]];
                fill_rect(&mut canvas, width, height, fill_rect_box, color_to_u8(fill));
            }
            "image" => {
                if let Some(img_id) = &dn.node.image {
                    if let Some(img) = images.get(img_id) {
                        let tint = dn.node.color.unwrap_or(DEFAULT_IMAGE_TINT);
                        draw_image(&mut canvas, width, height, rect, img, color_to_u8(tint));
                    }
                }
            }
            "text" => {
                if let Some(txt) = &dn.computed.text {
                    let col = dn.node.color.unwrap_or(DEFAULT_TEXT_COLOR);
                    let fs = dn
                        .computed
                        .font_size_px
                        .unwrap_or(DEFAULT_UI_FONT_SIZE * scale);
                    draw_text(
                        &mut canvas,
                        width,
                        height,
                        rect,
                        txt,
                        fs,
                        color_to_u8(col),
                        font,
                        false,
                    );
                }
            }
            _ => {}
        }
    }

    let layout = UiLayoutResult {
        id: doc_id.to_owned(),
        width,
        height,
        scale: normalize_f64(scale),
        at_tick,
        nodes: draw_nodes.into_iter().map(|d| d.computed).collect(),
        missing_glyphs: missing.into_iter().collect(),
    };
    Ok((layout, canvas))
}

/// Renders a UI document offscreen on the CPU and encodes it as deterministic 8-bit RGBA PNG bytes.
#[allow(clippy::too_many_arguments)]
pub fn render_ui_png(
    doc_id: &str,
    doc: &UiDocument,
    width: u32,
    height: u32,
    at_tick: u64,
    variables: &BTreeMap<String, GameValue>,
    images: &BTreeMap<String, DecodedImage>,
    font: Option<&TtfFont>,
) -> Result<(UiLayoutResult, Vec<u8>)> {
    let (layout, pixels) =
        render_ui_rgba8(doc_id, doc, width, height, at_tick, variables, images, font)?;
    let png_bytes = encode_rgba8_png(width, height, &pixels)?;
    Ok((layout, png_bytes))
}
