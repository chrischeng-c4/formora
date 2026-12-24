//! Selection state that a scene stores with a mesh. Formora keeps and checks it.
use crate::scene::unique_set;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Domain {
    Vertex,
    Edge,
    Face,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    content = "id",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum FaceRef {
    Polygon(String),
    Triangle(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "domain", rename_all = "snake_case", deny_unknown_fields)]
pub enum Component {
    Vertex { id: String },
    Edge { id: String },
    Face { face: FaceRef },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Elements {
    #[serde(default, deserialize_with = "unique_set")]
    pub vertices: BTreeSet<String>,
    #[serde(default, deserialize_with = "unique_set")]
    pub edges: BTreeSet<String>,
    #[serde(default, deserialize_with = "unique_set")]
    pub faces: BTreeSet<FaceRef>,
}

fn vertex_mode() -> BTreeSet<Domain> {
    BTreeSet::from([Domain::Vertex])
}
fn yes() -> bool {
    true
}
fn is_yes(value: &bool) -> bool {
    *value
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Editing {
    /// Whether an editor should highlight the selection.
    #[serde(default = "yes", skip_serializing_if = "is_yes")]
    pub preview: bool,
    #[serde(default = "vertex_mode", deserialize_with = "unique_set")]
    pub mode: BTreeSet<Domain>,
    #[serde(default)]
    pub selected: Elements,
    #[serde(default)]
    pub hidden: Elements,
    /// Selected components in the order of selection.
    #[serde(default)]
    pub history: Vec<Component>,
    pub active_face: Option<FaceRef>,
}
