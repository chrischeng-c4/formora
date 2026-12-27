//! Registered CLI/MCP operations for the compositor node graph and pixel sampling.
//! See `docs/compositor.md`.
use super::{
    ImageSampleResult, OutputFormat, RenderFramesResult, render_graph_frames_with_masks,
    sample_image_region, validate_graph_files,
};
use formora_core::composite::{
    CompositeGraphDoc, CompositeIssue, CompositeLink, CompositeNode, MAX_COMPOSITE_FRAMES,
    NodeTypeSpec, collect_graph_issues, node_type_specs, validate_graph,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::operation::{
    EditContext, ExternalContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::scene::check_new_id;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Registers `composite.*` and `image.sample` operations.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let example_graph = || {
        (
            "composite.set_graph",
            json!({
                "id": "grade",
                "nodes": {
                    "src": {"type": "solid_color", "params": {"width": 4, "height": 4, "color": [0.25, 0.25, 0.25, 1.0]}},
                    "exp": {"type": "exposure", "params": {"stops": 1.0}},
                    "out": {"type": "output"}
                },
                "links": [
                    {"from_node": "src", "from_socket": "image", "to_node": "exp", "to_socket": "image"},
                    {"from_node": "exp", "from_socket": "image", "to_node": "out", "to_socket": "image"}
                ]
            }),
        )
    };

    for operation in [
        Operation::edit(
            "composite.set_graph",
            "Validate and create or replace a JSON compositor node graph",
            composite_set_graph,
        )
        .example(example_graph().1),
        Operation::query(
            "composite.validate",
            "Check a compositor graph for missing inputs, type errors, cycles, and missing files",
            composite_validate,
        )
        .example_after([example_graph()], json!({"graph": "grade"})),
        Operation::query(
            "composite.node_types",
            "List supported compositor node types, sockets, and parameter schemas",
            composite_node_types,
        )
        .without_project()
        .example(json!({})),
        Operation::external(
            "composite.render",
            "Evaluate a compositor graph over an inclusive frame range and write PNG or EXR frames",
            composite_render,
        )
        .example_after(
            [example_graph()],
            json!({"graph": "grade", "start": 0, "end": 0, "format": "exr", "output": "comp_out"}),
        ),
        Operation::query(
            "image.sample",
            "Sample a pixel or region average from a PNG or EXR file as linear and sRGB RGBA",
            image_sample,
        )
        .without_project()
        .example(json!({"file": "video/frames/000000.png", "x": 0, "y": 0})),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

// ---- composite.set_graph ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetGraphInput {
    /// Composite graph ID (`1..=128` of `A-Z a-z 0-9 _ -`).
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// Complete map of node IDs to node definitions.
    nodes: BTreeMap<String, CompositeNode>,
    /// Directed socket links between nodes.
    #[serde(default)]
    links: Vec<CompositeLink>,
}

#[derive(Serialize, JsonSchema)]
struct SetGraphResult {
    id: String,
    node_count: usize,
    link_count: usize,
}

fn composite_set_graph(cx: &mut EditContext, input: SetGraphInput) -> Result<SetGraphResult> {
    check_new_id("/id", &input.id)?;
    let graph = CompositeGraphDoc {
        nodes: input.nodes,
        links: input.links,
    };
    validate_graph(&graph)?;
    let node_count = graph.nodes.len();
    let link_count = graph.links.len();
    cx.scene_mut()
        .composite_graphs
        .insert(input.id.clone(), graph);
    Ok(SetGraphResult {
        id: input.id,
        node_count,
        link_count,
    })
}

// ---- composite.validate ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ValidateGraphInput {
    /// Existing composite graph ID in the project.
    #[serde(default)]
    graph: Option<String>,
    /// Optional inline node map to validate instead of a stored graph.
    #[serde(default)]
    nodes: Option<BTreeMap<String, CompositeNode>>,
    /// Optional inline links paired with `nodes`.
    #[serde(default)]
    links: Option<Vec<CompositeLink>>,
    /// Optional inclusive start frame for verifying `sequence_input` files.
    #[serde(default)]
    start: Option<u64>,
    /// Optional inclusive end frame for verifying `sequence_input` files.
    #[serde(default)]
    end: Option<u64>,
}

#[derive(Serialize, JsonSchema)]
struct ValidateGraphResult {
    passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    graph: Option<String>,
    node_count: usize,
    issues: Vec<CompositeIssue>,
}

fn composite_validate(
    cx: &mut QueryContext,
    input: ValidateGraphInput,
) -> Result<ValidateGraphResult> {
    let owned_inline: CompositeGraphDoc;
    let (graph_ref, graph_name): (&CompositeGraphDoc, Option<String>) =
        if let Some(nodes) = input.nodes {
            owned_inline = CompositeGraphDoc {
                nodes,
                links: input.links.unwrap_or_default(),
            };
            (&owned_inline, input.graph)
        } else {
            let id = input.graph.ok_or_else(|| {
                Error::new(
                    Code::CompositeInvalidParameter,
                    "/graph",
                    "specify either \"graph\" or inline \"nodes\"",
                )
            })?;
            let scene = cx.scene()?;
            let g = scene.composite_graphs.get(&id).ok_or_else(|| {
                Error::new(
                    Code::CompositeNotFound,
                    "/graph",
                    format!("composite graph {} does not exist", quoted(&id)),
                )
                .hint("create it with composite.set_graph")
            })?;
            (g, Some(id))
        };

    let mut issues = collect_graph_issues(graph_ref);
    if let Ok(scene) = cx.scene() {
        for (nid, node) in &graph_ref.nodes {
            if node.node_type == "spline_mask" {
                if let Some(mask_id) = node.params.get("mask").and_then(serde_json::Value::as_str) {
                    if !scene.masks.contains_key(mask_id) {
                        issues.push(CompositeIssue {
                            code: Code::MaskNotFound.as_str().to_owned(),
                            path: format!("/nodes/{nid}/params/mask"),
                            message: format!("spline mask {} does not exist", quoted(mask_id)),
                            node: Some(nid.clone()),
                        });
                    }
                }
            }
        }
    }
    let range = match (input.start, input.end) {
        (Some(s), Some(e)) if e >= s => {
            let count = e.checked_sub(s).and_then(|d| d.checked_add(1));
            if count.is_none_or(|c| c > MAX_COMPOSITE_FRAMES) {
                return Err(Error::new(
                    Code::LimitExceeded,
                    "/end",
                    format!("frame range {s}..={e} exceeds maximum {MAX_COMPOSITE_FRAMES} frames"),
                ));
            }
            Some((s, e))
        }
        _ => None,
    };
    issues.extend(validate_graph_files(graph_ref, range));
    let passed = issues.is_empty();
    Ok(ValidateGraphResult {
        passed,
        graph: graph_name,
        node_count: graph_ref.nodes.len(),
        issues,
    })
}

// ---- composite.node_types ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EmptyInput {}

#[derive(Serialize, JsonSchema)]
struct NodeTypesResult {
    node_types: Vec<NodeTypeSpec>,
}

fn composite_node_types(_cx: &mut QueryContext, _input: EmptyInput) -> Result<NodeTypesResult> {
    Ok(NodeTypesResult {
        node_types: node_type_specs(),
    })
}

// ---- composite.render ----

fn default_threads() -> usize {
    1
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenderInput {
    /// Existing composite graph ID in the project.
    graph: String,
    /// Inclusive zero-based start frame.
    start: u64,
    /// Inclusive zero-based end frame (`>= start`).
    end: u64,
    /// Output directory for rendered frames (`000000.png`.. or `000000.exr`..).
    output: PathBuf,
    /// Output image format (`png` or `exr`, default `png`).
    #[serde(default)]
    format: OutputFormat,
    /// Number of deterministic worker threads (`1..=64`, default `1`).
    #[serde(default = "default_threads")]
    threads: usize,
}

fn composite_render(cx: &mut ExternalContext, input: RenderInput) -> Result<RenderFramesResult> {
    if cx.is_in_project(&input.output) {
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            "composite render output directory must be outside the project folder",
        ));
    }
    let scene = cx.scene()?;
    let graph = scene.composite_graphs.get(&input.graph).ok_or_else(|| {
        Error::new(
            Code::CompositeNotFound,
            "/graph",
            format!("composite graph {} does not exist", quoted(&input.graph)),
        )
        .hint("create it with composite.set_graph")
    })?;
    render_graph_frames_with_masks(
        &input.graph,
        graph,
        &scene.masks,
        input.start,
        input.end,
        &input.output,
        input.format,
        input.threads,
    )
}

// ---- image.sample ----

fn default_one() -> u32 {
    1
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImageSampleInput {
    /// Path to a PNG or OpenEXR image file.
    file: PathBuf,
    /// Zero-based pixel X coordinate from left edge.
    x: u32,
    /// Zero-based pixel Y coordinate from top edge.
    y: u32,
    /// Sample region width in pixels (default `1`).
    #[serde(default = "default_one")]
    width: u32,
    /// Sample region height in pixels (default `1`).
    #[serde(default = "default_one")]
    height: u32,
    /// Optional multi-layer EXR pass/layer name (default `"color"`).
    #[serde(default)]
    pass: Option<String>,
}

fn image_sample(_cx: &mut QueryContext, input: ImageSampleInput) -> Result<ImageSampleResult> {
    sample_image_region(
        &input.file,
        input.pass.as_deref(),
        input.x,
        input.y,
        input.width,
        input.height,
    )
}
