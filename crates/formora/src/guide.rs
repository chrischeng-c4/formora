//! Built-in agent guide topics compiled directly into the `formora` binary.
//! See `docs/guide/*.md` and `skills/formora/SKILL.md`.
use formora_core::error::{Code, Error, did_you_mean, quoted};
use formora_core::operation::{Operation, QueryContext, RegistrationError, Registry, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Maximum permitted byte length for any single guide topic page.
pub const MAX_GUIDE_BYTES: usize = 8_192;

struct Topic {
    topic: &'static str,
    title: &'static str,
    summary: &'static str,
    content: &'static str,
}

const TOPICS: &[Topic] = &[
    Topic {
        topic: "getting-started",
        title: "Getting Started",
        summary: "Initialize a project, discover operations, edit atomically, validate, render, and undo.",
        content: include_str!("../../../docs/guide/getting-started.md"),
    },
    Topic {
        topic: "modeling",
        title: "Modeling",
        summary: "Create primitives, bevel edges, project UVs, add modifiers, curves, and implicit volumes.",
        content: include_str!("../../../docs/guide/modeling.md"),
    },
    Topic {
        topic: "materials-rendering",
        title: "Materials and Rendering",
        summary: "Author PBR materials, generate procedural textures, and render images or contact sheets.",
        content: include_str!("../../../docs/guide/materials-rendering.md"),
    },
    Topic {
        topic: "animation",
        title: "Animation",
        summary: "Build skeletal rigs, add IK constraints, keyframe actions, and create shape keys.",
        content: include_str!("../../../docs/guide/animation.md"),
    },
    Topic {
        topic: "games",
        title: "Games",
        summary: "Create game templates, configure input maps, and run deterministic fixed-tick simulations.",
        content: include_str!("../../../docs/guide/games.md"),
    },
    Topic {
        topic: "assets",
        title: "Asset Libraries",
        summary: "Register read-only libraries, search, link, append, inspect dependencies, check, and relink.",
        content: include_str!("../../../docs/guide/assets.md"),
    },
    Topic {
        topic: "interchange",
        title: "Interchange",
        summary: "Export, inspect, and import glTF, GLB, OBJ, STL, PLY, USD (.usda/.usdz), FBX, and Alembic (.abc).",
        content: include_str!("../../../docs/guide/interchange.md"),
    },
    Topic {
        topic: "merging",
        title: "Diff and Three-Way Merge",
        summary: "Compare projects semantically, run three-way merges, and resolve recorded conflicts.",
        content: include_str!("../../../docs/guide/merging.md"),
    },
    Topic {
        topic: "packaging",
        title: "Cooking and Packaging",
        summary: "Cook deterministic content, package with a runtime executable, verify hashes, and run headlessly.",
        content: include_str!("../../../docs/guide/packaging.md"),
    },
    Topic {
        topic: "performance",
        title: "Profiling and Budgets",
        summary: "Measure deterministic scene costs, enforce named budgets, and detect regressions.",
        content: include_str!("../../../docs/guide/performance.md"),
    },
];

/// Registers `guide.list` and `guide.show`.
pub(crate) fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    for operation in [
        Operation::query(
            "guide.list",
            "List built-in agent guide topics compiled into this binary",
            guide_list,
        )
        .without_project()
        .example(json!({})),
        Operation::query(
            "guide.show",
            "Show one built-in agent guide topic by name",
            guide_show,
        )
        .without_project()
        .example(json!({"topic": "packaging"})),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GuideListInput {}

/// Summary of one available guide topic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct GuideTopicSummary {
    pub topic: String,
    pub title: String,
    pub summary: String,
    pub bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
struct GuideListResult {
    topics: Vec<GuideTopicSummary>,
}

fn guide_list(_cx: &mut QueryContext, _input: GuideListInput) -> Result<GuideListResult> {
    let topics = TOPICS
        .iter()
        .map(|entry| GuideTopicSummary {
            topic: entry.topic.to_string(),
            title: entry.title.to_string(),
            summary: entry.summary.to_string(),
            bytes: entry.content.len(),
        })
        .collect();
    Ok(GuideListResult { topics })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GuideShowInput {
    /// Topic identifier returned by `guide.list` (for example `packaging`).
    topic: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
struct GuideShowResult {
    topic: String,
    title: String,
    bytes: usize,
    content: String,
}

fn guide_show(_cx: &mut QueryContext, input: GuideShowInput) -> Result<GuideShowResult> {
    let Some(entry) = TOPICS.iter().find(|entry| entry.topic == input.topic) else {
        let suggestion = did_you_mean(&input.topic, TOPICS.iter().map(|entry| entry.topic));
        let hint = if suggestion.is_empty() {
            "run guide.list to see available topics".to_string()
        } else {
            suggestion
        };
        return Err(Error::new(
            Code::GuideNotFound,
            "/topic",
            format!("guide topic {} does not exist", quoted(&input.topic)),
        )
        .hint(hint));
    };
    Ok(GuideShowResult {
        topic: entry.topic.to_string(),
        title: entry.title.to_string(),
        bytes: entry.content.len(),
        content: entry.content.to_string(),
    })
}
