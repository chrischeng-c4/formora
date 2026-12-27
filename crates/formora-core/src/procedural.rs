//! Procedural JSON node graph data model, bindings, and structural scene validation.
//! See `docs/procedural.md`.
use crate::project::AssetId;
use crate::references::{Named, Referrer};
use crate::scene::{Result, Scene, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Supported procedural graph document version.
pub const GRAPH_VERSION: u32 = 1;
/// Maximum number of nodes allowed in a single procedural graph.
pub const MAX_NODES: usize = 4_096;
/// Maximum number of links allowed in a single procedural graph.
pub const MAX_LINKS: usize = 16_384;
/// Maximum iterations allowed for a `repeat` node.
pub const MAX_REPEAT_ITERATIONS: u64 = 1_000;
/// Maximum faces produced by procedural evaluation or realization.
pub const MAX_FACES: u64 = 4_000_000;
/// Maximum instances produced by procedural evaluation.
pub const MAX_INSTANCES: u64 = 1_000_000;

/// Socket data types supported by procedural node graphs.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SocketType {
    Geometry,
    Float,
    Int,
    Bool,
    Vec3,
    String,
}

impl SocketType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Geometry => "geometry",
            Self::Float => "float",
            Self::Int => "int",
            Self::Bool => "bool",
            Self::Vec3 => "vec3",
            Self::String => "string",
        }
    }

    /// Returns true if a value of `self` can connect to an input socket of type `target`.
    /// Exact matches are always valid, and `int` widens losslessly to `float`.
    pub const fn compatible_with(self, target: Self) -> bool {
        matches!((self, target), (a, b) if a as u8 == b as u8)
            || matches!((self, target), (Self::Int, Self::Float))
    }
}

/// One node instance inside a procedural graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeDef {
    /// Unique node ID within the graph (1..=128 of `A-Z a-z 0-9 _ -`).
    pub id: String,
    /// Node type name from `procedural.nodes`.
    #[serde(rename = "type")]
    pub node_type: String,
    /// Literal input values keyed by input socket name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, Value>,
    /// Optional human-readable label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// One directed link between a source node output socket and a target node input socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkDef {
    /// Source node ID.
    pub from_node: String,
    /// Source output socket name.
    pub from_socket: String,
    /// Target node ID.
    pub to_node: String,
    /// Target input socket name.
    pub to_socket: String,
}

/// Exposed input parameter definition on a procedural graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphInputDef {
    /// Parameter socket type.
    #[serde(rename = "type")]
    pub socket_type: SocketType,
    /// Default JSON value used when not overridden by `params`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// Optional description of the parameter and its units.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

/// Exposed output definition on a procedural graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphOutputDef {
    /// Output socket type.
    #[serde(rename = "type")]
    pub socket_type: SocketType,
    /// Optional description of the output.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

/// Stored procedural JSON node graph document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProceduralGraph {
    /// Format version (must be `1`).
    pub version: u32,
    /// Node instances in the graph.
    pub nodes: Vec<NodeDef>,
    /// Directed socket links connecting nodes.
    #[serde(default)]
    pub links: Vec<LinkDef>,
    /// Exposed graph input parameter definitions.
    #[serde(default)]
    pub inputs: BTreeMap<String, GraphInputDef>,
    /// Exposed graph output definitions.
    #[serde(default)]
    pub outputs: BTreeMap<String, GraphOutputDef>,
}

/// Binding attaching a procedural graph and optional parameter overrides to a scene entity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProceduralBinding {
    /// ID of a graph stored in `procedural_graphs`.
    pub graph: String,
    /// Parameter overrides merged over the graph's `inputs.<name>.default`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, Value>,
}

/// Computes lowercase SHA-256 hex digest using the shared `formora-core` hasher.
pub fn sha256_hex(bytes: &[u8]) -> String {
    AssetId::of(bytes).to_string()
}

/// Validates structural integrity of `procedural_graphs` and `procedural_bindings` in a scene.
/// Full node-catalog type checking and cycle checks run in `formora-mesh` on `procedural.set_graph`
/// and during graph evaluation.
pub(crate) fn validate(scene: &Scene) -> Result<()> {
    for (id, graph) in &scene.procedural_graphs {
        if !valid_id(id) {
            return fail(format!("invalid procedural graph ID: {id}"));
        }
        if graph.version != GRAPH_VERSION {
            return fail(format!(
                "procedural graph {id} has unsupported version {}, expected {GRAPH_VERSION}",
                graph.version
            ));
        }
        if graph.nodes.len() > MAX_NODES {
            return fail(format!(
                "procedural graph {id} exceeds node limit {MAX_NODES}"
            ));
        }
        if graph.links.len() > MAX_LINKS {
            return fail(format!(
                "procedural graph {id} exceeds link limit {MAX_LINKS}"
            ));
        }
        let mut node_ids = BTreeSet::new();
        for node in &graph.nodes {
            if !valid_id(&node.id) {
                return fail(format!("invalid procedural node ID: {}", node.id));
            }
            if !node_ids.insert(node.id.as_str()) {
                return fail(format!(
                    "duplicate procedural node ID {} in graph {id}",
                    node.id
                ));
            }
        }
        for link in &graph.links {
            if !node_ids.contains(link.from_node.as_str()) {
                return fail(format!(
                    "procedural graph {id} link refers to missing node {}",
                    link.from_node
                ));
            }
            if !node_ids.contains(link.to_node.as_str()) {
                return fail(format!(
                    "procedural graph {id} link refers to missing node {}",
                    link.to_node
                ));
            }
        }
    }
    for (entity_id, binding) in &scene.procedural_bindings {
        if !scene.entities.contains_key(entity_id) {
            return fail(format!(
                "procedural_bindings/{entity_id} refers to missing entity {entity_id}"
            ));
        }
        if !scene.procedural_graphs.contains_key(&binding.graph) {
            return fail(format!(
                "procedural_bindings/{entity_id} refers to missing graph {}",
                binding.graph
            ));
        }
    }
    Ok(())
}

/// Visits entity references held by procedural bindings.
pub(crate) fn visit_references<'a>(
    scene: &'a Scene,
    visit: &mut impl FnMut(Referrer<'a>, Named, &'a str),
) {
    for entity_id in scene.procedural_bindings.keys() {
        visit(
            Referrer::ProceduralBinding(entity_id),
            Named::Entity,
            entity_id,
        );
    }
}
