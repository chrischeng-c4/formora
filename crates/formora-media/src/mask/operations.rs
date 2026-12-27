//! Registered CLI/MCP operations for keyframed spline masks (`mask.set`, `mask.render`).
//! See `docs/tracking-masks.md`.
use super::{MaskRenderResult, render_mask_frames};
use formora_core::error::{Code, Error, quoted};
use formora_core::operation::{
    EditContext, ExternalContext, Operation, RegistrationError, Registry, Result,
};
use formora_core::scene::check_new_id;
use formora_core::tracking_mask::{MaskSpline, SplineMaskDoc, validate_mask_doc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::PathBuf;

/// Registers `mask.set` and `mask.render`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let example_mask = || {
        (
            "mask.set",
            json!({
                "id": "m1",
                "width": 64,
                "height": 64,
                "feather": 0.0,
                "splines": [{
                    "id": "rect",
                    "mode": "add",
                    "closed": true,
                    "points": [
                        {"pos": [16.0, 16.0]},
                        {"pos": [48.0, 16.0]},
                        {"pos": [48.0, 48.0]},
                        {"pos": [16.0, 48.0]}
                    ]
                }]
            }),
        )
    };

    for operation in [
        Operation::edit(
            "mask.set",
            "Create or update a keyframed closed cubic Bezier spline mask",
            mask_set,
        )
        .example(example_mask().1),
        Operation::external(
            "mask.render",
            "Render a spline mask over an inclusive frame range as grayscale PNG frames",
            mask_render,
        )
        .example_after(
            [example_mask()],
            json!({"mask": "m1", "start": 0, "end": 0, "output": "mask_out"}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MaskSetInput {
    /// Spline mask ID (`1..=128` of `A-Z a-z 0-9 _ -`).
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// Canvas width in pixels (`1..=8192`).
    width: u32,
    /// Canvas height in pixels (`1..=8192`).
    height: u32,
    /// Gaussian feather radius in pixels (`0.0..=500.0`, default `0.0`).
    #[serde(default)]
    feather: f64,
    /// Ordered closed cubic Bezier splines (`add` / `subtract`).
    #[serde(default)]
    splines: Vec<MaskSpline>,
}

#[derive(Serialize, JsonSchema)]
struct MaskSetResult {
    id: String,
    width: u32,
    height: u32,
    feather: f64,
    spline_count: usize,
}

fn mask_set(cx: &mut EditContext, input: MaskSetInput) -> Result<MaskSetResult> {
    if check_new_id("/id", &input.id).is_err() {
        return Err(Error::new(
            Code::MaskInvalidParameter,
            "/id",
            format!("invalid mask ID {}", quoted(&input.id)),
        )
        .hint("use 1..=128 characters from A-Z, a-z, 0-9, _, -"));
    }
    let doc = SplineMaskDoc {
        width: input.width,
        height: input.height,
        feather: input.feather,
        splines: input.splines,
    };
    validate_mask_doc(&doc, "")?;
    let spline_count = doc.splines.len();
    cx.scene_mut().masks.insert(input.id.clone(), doc);
    Ok(MaskSetResult {
        id: input.id,
        width: input.width,
        height: input.height,
        feather: input.feather,
        spline_count,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MaskRenderInput {
    /// Existing spline mask ID in the project.
    mask: String,
    /// Inclusive zero-based start frame.
    start: u64,
    /// Inclusive zero-based end frame (`>= start`).
    end: u64,
    /// Output directory for grayscale PNG frames (`000000.png`..).
    output: PathBuf,
}

fn mask_render(cx: &mut ExternalContext, input: MaskRenderInput) -> Result<MaskRenderResult> {
    if cx.is_in_project(&input.output) {
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            "mask render output directory must be outside the project folder",
        ));
    }
    let scene = cx.scene()?;
    let mask = scene.masks.get(&input.mask).ok_or_else(|| {
        Error::new(
            Code::MaskNotFound,
            "/mask",
            format!("spline mask {} does not exist", quoted(&input.mask)),
        )
        .hint("create it with mask.set")
    })?;
    render_mask_frames(&input.mask, mask, input.start, input.end, &input.output)
}
