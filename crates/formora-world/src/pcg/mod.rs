//! PCG graph compilation, DAG validation, port type checking, chunk evaluation,
//! incremental dirty-tile detection, and deterministic multi-threaded execution.
pub mod operations;
pub mod sampling;
pub mod storage;
pub mod surface;

use crate::noise::fbm_2d;
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use formora_core::pcg::{ExclusionShapeDoc, PcgGraphDoc, PcgNodeDoc, chunk_key};
use formora_core::terrain::TerrainData;
use sampling::{
    PointState, RandomTransformSpec, apply_random_transform, generate_jitter_grid,
    generate_poisson, hash_node_seed, hash_point_f64, poisson_halo_m, quat_align_z_to_normal,
    quat_mul, quat_normalize,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use storage::{InstanceRecord, encode_chunk, sort_canonical};
use surface::SurfaceSampler;

/// Port data type in a PCG DAG.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortType {
    PointStream,
    SpawnSet,
}

impl PortType {
    fn as_str(self) -> &'static str {
        match self {
            Self::PointStream => "PointStream",
            Self::SpawnSet => "SpawnSet",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceMode {
    #[default]
    JitterGrid,
    Poisson,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SurfacePointsParams {
    #[serde(default)]
    pub mode: SurfaceMode,
    pub density: Option<f64>,
    pub min_distance_m: Option<f64>,
    #[serde(default)]
    pub seed_offset: u64,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FilterSlopeParams {
    #[serde(default)]
    pub min_degrees: f64,
    #[serde(default = "default_90")]
    pub max_degrees: f64,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FilterHeightParams {
    pub min_m: Option<f64>,
    pub max_m: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FilterLayerParams {
    pub layer: String,
    #[serde(default)]
    pub min_weight: f64,
    #[serde(default = "default_1")]
    pub max_weight: f64,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExcludeShapeParams {
    pub shape_id: Option<String>,
    pub shape: Option<ExclusionShapeDoc>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoiseDensityParams {
    #[serde(default = "default_noise_freq")]
    pub frequency: f64,
    #[serde(default = "default_noise_octaves")]
    pub octaves: u32,
    #[serde(default)]
    pub min_value: f64,
    #[serde(default = "default_1")]
    pub max_value: f64,
    pub threshold: Option<f64>,
    #[serde(default)]
    pub seed_offset: u64,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RandomTransformParams {
    #[serde(default = "default_1")]
    pub scale_min: f64,
    #[serde(default = "default_1")]
    pub scale_max: f64,
    #[serde(default = "default_true")]
    pub uniform_scale: bool,
    #[serde(default)]
    pub yaw_min_degrees: f64,
    #[serde(default = "default_360")]
    pub yaw_max_degrees: f64,
    #[serde(default)]
    pub tilt_max_degrees: f64,
    #[serde(default)]
    pub seed_offset: u64,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AlignToNormalParams {
    #[serde(default = "default_1")]
    pub strength: f64,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnPrototype {
    pub id: String,
    pub weight: f64,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnParams {
    pub prototypes: Vec<SpawnPrototype>,
    #[serde(default)]
    pub seed_offset: u64,
}

fn default_1() -> f64 {
    1.0
}
fn default_90() -> f64 {
    90.0
}
fn default_360() -> f64 {
    360.0
}
fn default_true() -> bool {
    true
}
fn default_noise_freq() -> f64 {
    0.01
}
fn default_noise_octaves() -> u32 {
    3
}

/// Validated typed representation of a PCG node.
#[derive(Debug, Clone)]
pub enum CompiledKind {
    SurfacePoints {
        mode: SurfaceMode,
        density: f64,
        min_distance_m: f64,
        seed_offset: u64,
    },
    FilterSlope {
        min_degrees: f64,
        max_degrees: f64,
    },
    FilterHeight {
        min_m: f64,
        max_m: f64,
    },
    FilterLayer {
        layer: String,
        min_weight: f64,
        max_weight: f64,
    },
    ExcludeShape {
        shape_id: Option<String>,
        shape: Option<ExclusionShapeDoc>,
    },
    NoiseDensity {
        frequency: f64,
        octaves: u32,
        min_value: f64,
        max_value: f64,
        threshold: Option<f64>,
        seed_offset: u64,
    },
    RandomTransform {
        scale_min: f64,
        scale_max: f64,
        uniform_scale: bool,
        yaw_min_degrees: f64,
        yaw_max_degrees: f64,
        tilt_max_degrees: f64,
        seed_offset: u64,
    },
    AlignToNormal {
        strength: f64,
    },
    Merge,
    Spawn {
        prototypes: Vec<(String, f64, u32)>, // (id, cumulative_weight, global_proto_index)
        total_weight: f64,
        seed_offset: u64,
    },
}

#[derive(Debug, Clone)]
pub struct CompiledNode {
    pub id: String,
    pub kind: CompiledKind,
    pub inputs: Vec<usize>, // sorted by source node ID for deterministic merge order
}

#[derive(Debug, Clone)]
pub struct CompiledGraph {
    pub nodes: Vec<CompiledNode>, // in deterministic topological order
    pub prototypes: Vec<String>,
    pub referenced_layers: BTreeSet<String>,
    pub poisson_halo_m: f64,
}

fn parse_params<T: for<'de> Deserialize<'de>>(node: &PcgNodeDoc) -> Result<T> {
    let val = if node.params.is_null() {
        Value::Object(serde_json::Map::new())
    } else {
        node.params.clone()
    };
    serde_json::from_value(val).map_err(|e| {
        Error::new(
            Code::PcgInvalidParameter,
            format!("/nodes/{}/params", node.id),
            format!("node {}: invalid parameters: {e}", node.id),
        )
        .details(serde_json::Map::from_iter([(
            "node".into(),
            json!(node.id),
        )]))
    })
}

fn node_invalid(node_id: &str, message: impl Into<String>) -> Error {
    Error::new(
        Code::PcgInvalidParameter,
        format!("/nodes/{node_id}/params"),
        format!("node {node_id}: {}", message.into()),
    )
    .details(serde_json::Map::from_iter([(
        "node".into(),
        json!(node_id),
    )]))
}

fn type_mismatch(node_id: &str, message: impl Into<String>) -> Error {
    Error::new(
        Code::PcgTypeMismatch,
        format!("/nodes/{node_id}"),
        message.into(),
    )
    .details(serde_json::Map::from_iter([(
        "node".into(),
        json!(node_id),
    )]))
}

/// Validates acyclicity, node kinds, port types, and parameters, returning a compiled DAG.
pub fn compile_graph(doc: &PcgGraphDoc) -> Result<CompiledGraph> {
    let mut node_map: BTreeMap<&str, &PcgNodeDoc> = BTreeMap::new();
    for node in &doc.nodes {
        formora_core::pcg::check_id("/nodes", &node.id)?;
        if node_map.insert(node.id.as_str(), node).is_some() {
            return Err(Error::new(
                Code::PcgInvalidParameter,
                "/nodes",
                format!("duplicate node ID {:?}", node.id),
            ));
        }
    }

    // Validate node types and parse parameters.
    let mut parsed_kinds: BTreeMap<&str, (CompiledKind, PortType)> = BTreeMap::new();
    let mut proto_set: BTreeSet<String> = BTreeSet::new();
    let mut referenced_layers: BTreeSet<String> = BTreeSet::new();
    let mut max_poisson_halo = 0.0_f64;

    for (&nid, &node) in &node_map {
        let (kind, out_ty) = match node.kind.as_str() {
            "surface_points" => {
                let p: SurfacePointsParams = parse_params(node)?;
                let density = p.density.unwrap_or(0.1);
                let min_distance_m = p.min_distance_m.unwrap_or(2.0);
                match p.mode {
                    SurfaceMode::JitterGrid => {
                        if !density.is_finite() || density <= 0.0 {
                            return Err(node_invalid(nid, "density must be finite and positive"));
                        }
                    }
                    SurfaceMode::Poisson => {
                        if !min_distance_m.is_finite() || min_distance_m <= 0.0 {
                            return Err(node_invalid(
                                nid,
                                "min_distance_m must be finite and positive",
                            ));
                        }
                        max_poisson_halo = max_poisson_halo.max(poisson_halo_m(min_distance_m));
                    }
                }
                (
                    CompiledKind::SurfacePoints {
                        mode: p.mode,
                        density,
                        min_distance_m,
                        seed_offset: p.seed_offset,
                    },
                    PortType::PointStream,
                )
            }
            "filter_slope" => {
                let p: FilterSlopeParams = parse_params(node)?;
                if !p.min_degrees.is_finite() || !(0.0..=90.0).contains(&p.min_degrees) {
                    return Err(node_invalid(nid, "min_degrees must be in [0, 90]"));
                }
                if !p.max_degrees.is_finite() || !(0.0..=90.0).contains(&p.max_degrees) {
                    return Err(node_invalid(nid, "max_degrees must be in [0, 90]"));
                }
                if p.min_degrees > p.max_degrees {
                    return Err(node_invalid(nid, "min_degrees must be <= max_degrees"));
                }
                (
                    CompiledKind::FilterSlope {
                        min_degrees: p.min_degrees,
                        max_degrees: p.max_degrees,
                    },
                    PortType::PointStream,
                )
            }
            "filter_height" => {
                let p: FilterHeightParams = parse_params(node)?;
                let min_m = p.min_m.unwrap_or(f64::NEG_INFINITY);
                let max_m = p.max_m.unwrap_or(f64::INFINITY);
                if min_m.is_nan() || max_m.is_nan() || min_m > max_m {
                    return Err(node_invalid(nid, "invalid height range [min_m, max_m]"));
                }
                (
                    CompiledKind::FilterHeight { min_m, max_m },
                    PortType::PointStream,
                )
            }
            "filter_layer" => {
                let p: FilterLayerParams = parse_params(node)?;
                if p.layer.trim().is_empty() {
                    return Err(node_invalid(nid, "layer must not be empty"));
                }
                if !p.min_weight.is_finite()
                    || !p.max_weight.is_finite()
                    || !(0.0..=1.0).contains(&p.min_weight)
                    || !(0.0..=1.0).contains(&p.max_weight)
                    || p.min_weight > p.max_weight
                {
                    return Err(node_invalid(
                        nid,
                        "min_weight and max_weight must be in [0, 1] with min <= max",
                    ));
                }
                referenced_layers.insert(p.layer.clone());
                (
                    CompiledKind::FilterLayer {
                        layer: p.layer,
                        min_weight: p.min_weight,
                        max_weight: p.max_weight,
                    },
                    PortType::PointStream,
                )
            }
            "exclude_shape" => {
                let p: ExcludeShapeParams = parse_params(node)?;
                if let Some(ref shape) = p.shape {
                    shape
                        .validate(&format!("node {nid}"))
                        .map_err(|e| node_invalid(nid, e.0))?;
                }
                (
                    CompiledKind::ExcludeShape {
                        shape_id: p.shape_id,
                        shape: p.shape,
                    },
                    PortType::PointStream,
                )
            }
            "noise_density" => {
                let p: NoiseDensityParams = parse_params(node)?;
                if !p.frequency.is_finite() || p.frequency <= 0.0 {
                    return Err(node_invalid(nid, "frequency must be finite and positive"));
                }
                if p.octaves == 0 || p.octaves > crate::noise::MAX_OCTAVES {
                    return Err(node_invalid(nid, "octaves must be in 1..=16"));
                }
                if !p.min_value.is_finite() || !p.max_value.is_finite() {
                    return Err(node_invalid(nid, "min_value and max_value must be finite"));
                }
                if let Some(th) = p.threshold {
                    if !th.is_finite() || !(0.0..=1.0).contains(&th) {
                        return Err(node_invalid(nid, "threshold must be in [0, 1]"));
                    }
                }
                (
                    CompiledKind::NoiseDensity {
                        frequency: p.frequency,
                        octaves: p.octaves,
                        min_value: p.min_value,
                        max_value: p.max_value,
                        threshold: p.threshold,
                        seed_offset: p.seed_offset,
                    },
                    PortType::PointStream,
                )
            }
            "random_transform" => {
                let p: RandomTransformParams = parse_params(node)?;
                if !p.scale_min.is_finite()
                    || !p.scale_max.is_finite()
                    || p.scale_min <= 0.0
                    || p.scale_max < p.scale_min
                {
                    return Err(node_invalid(
                        nid,
                        "scale_min and scale_max must be positive with scale_min <= scale_max",
                    ));
                }
                if !p.yaw_min_degrees.is_finite()
                    || !p.yaw_max_degrees.is_finite()
                    || p.yaw_min_degrees > p.yaw_max_degrees
                {
                    return Err(node_invalid(
                        nid,
                        "yaw_min_degrees and yaw_max_degrees must be finite with min <= max",
                    ));
                }
                if !p.tilt_max_degrees.is_finite() || !(0.0..=90.0).contains(&p.tilt_max_degrees) {
                    return Err(node_invalid(nid, "tilt_max_degrees must be in [0, 90]"));
                }
                (
                    CompiledKind::RandomTransform {
                        scale_min: p.scale_min,
                        scale_max: p.scale_max,
                        uniform_scale: p.uniform_scale,
                        yaw_min_degrees: p.yaw_min_degrees,
                        yaw_max_degrees: p.yaw_max_degrees,
                        tilt_max_degrees: p.tilt_max_degrees,
                        seed_offset: p.seed_offset,
                    },
                    PortType::PointStream,
                )
            }
            "align_to_normal" => {
                let p: AlignToNormalParams = parse_params(node)?;
                if !p.strength.is_finite() || !(0.0..=1.0).contains(&p.strength) {
                    return Err(node_invalid(nid, "strength must be in [0, 1]"));
                }
                (
                    CompiledKind::AlignToNormal {
                        strength: p.strength,
                    },
                    PortType::PointStream,
                )
            }
            "merge" => (CompiledKind::Merge, PortType::PointStream),
            "spawn" => {
                let p: SpawnParams = parse_params(node)?;
                if p.prototypes.is_empty() {
                    return Err(node_invalid(nid, "spawn requires at least one prototype"));
                }
                let mut total_w = 0.0_f64;
                let mut list = Vec::with_capacity(p.prototypes.len());
                for proto in &p.prototypes {
                    if proto.id.trim().is_empty() {
                        return Err(node_invalid(nid, "prototype id must not be empty"));
                    }
                    if !proto.weight.is_finite() || proto.weight <= 0.0 {
                        return Err(node_invalid(
                            nid,
                            format!(
                                "prototype {:?} weight must be finite and positive",
                                proto.id
                            ),
                        ));
                    }
                    total_w += proto.weight;
                    proto_set.insert(proto.id.clone());
                    list.push((proto.id.clone(), total_w, 0));
                }
                (
                    CompiledKind::Spawn {
                        prototypes: list,
                        total_weight: total_w,
                        seed_offset: p.seed_offset,
                    },
                    PortType::SpawnSet,
                )
            }
            other => {
                return Err(Error::new(
                    Code::PcgUnknownNode,
                    format!("/nodes/{nid}/type"),
                    format!("node {nid}: unknown node type {other:?}"),
                )
                .details(serde_json::Map::from_iter([
                    ("node".into(), json!(nid)),
                    ("type".into(), json!(other)),
                ])));
            }
        };
        parsed_kinds.insert(nid, (kind, out_ty));
    }

    // Build adjacency and validate edge node references.
    let mut incoming: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut outgoing: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut indegree: BTreeMap<&str, usize> = BTreeMap::new();
    for &nid in node_map.keys() {
        incoming.insert(nid, Vec::new());
        outgoing.insert(nid, Vec::new());
        indegree.insert(nid, 0);
    }

    for edge in &doc.edges {
        if !node_map.contains_key(edge.from.as_str()) {
            return Err(type_mismatch(
                &edge.to,
                format!("edge references missing source node {:?}", edge.from),
            ));
        }
        if !node_map.contains_key(edge.to.as_str()) {
            return Err(type_mismatch(
                &edge.to,
                format!("edge references missing target node {:?}", edge.to),
            ));
        }
        if edge.from_port != "out" || edge.to_port != "in" {
            return Err(type_mismatch(
                &edge.to,
                format!(
                    "node {}: unsupported port connection {}:{} -> {}:{}",
                    edge.to, edge.from, edge.from_port, edge.to, edge.to_port
                ),
            ));
        }
        incoming
            .entry(edge.to.as_str())
            .or_default()
            .push(edge.from.as_str());
        outgoing
            .entry(edge.from.as_str())
            .or_default()
            .push(edge.to.as_str());
        *indegree.entry(edge.to.as_str()).or_default() += 1;
    }

    // Deterministic Kahn topological sort using BTreeSet.
    let mut ready: BTreeSet<&str> = indegree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(&id, _)| id)
        .collect();
    let mut topo: Vec<&str> = Vec::with_capacity(node_map.len());
    while let Some(nid) = ready.pop_first() {
        topo.push(nid);
        if let Some(outs) = outgoing.get(nid) {
            for &dst in outs {
                if let Some(deg) = indegree.get_mut(dst) {
                    *deg -= 1;
                    if *deg == 0 {
                        ready.insert(dst);
                    }
                }
            }
        }
    }
    if topo.len() != node_map.len() {
        let cycle_nodes: Vec<String> = indegree
            .iter()
            .filter(|&(_, &deg)| deg > 0)
            .map(|(&id, _)| id.to_owned())
            .collect();
        return Err(Error::new(
            Code::PcgCycle,
            "/edges",
            format!(
                "PCG graph contains a cycle involving nodes: {}",
                cycle_nodes.join(", ")
            ),
        )
        .details(serde_json::Map::from_iter([(
            "nodes".into(),
            json!(cycle_nodes),
        )])));
    }

    // Check port types and input arities in topological order.
    for &nid in &topo {
        let (ref kind, _) = parsed_kinds[nid];
        let mut ins = incoming[nid].clone();
        ins.sort_unstable();
        match kind {
            CompiledKind::SurfacePoints { .. } => {
                if !ins.is_empty() {
                    return Err(type_mismatch(
                        nid,
                        format!(
                            "node {nid}: surface_points accepts 0 inputs, got {}",
                            ins.len()
                        ),
                    ));
                }
            }
            CompiledKind::Merge => {
                if ins.is_empty() {
                    return Err(type_mismatch(
                        nid,
                        format!("node {nid}: merge requires at least 1 PointStream input"),
                    ));
                }
                for src in ins {
                    let src_ty = parsed_kinds[src].1;
                    if src_ty != PortType::PointStream {
                        return Err(type_mismatch(
                            nid,
                            format!(
                                "node {nid}: expected PointStream input from {src}, got {}",
                                src_ty.as_str()
                            ),
                        ));
                    }
                }
            }
            _ => {
                if ins.len() != 1 {
                    return Err(type_mismatch(
                        nid,
                        format!(
                            "node {nid}: expected exactly 1 PointStream input, got {}",
                            ins.len()
                        ),
                    ));
                }
                let src = ins[0];
                let src_ty = parsed_kinds[src].1;
                if src_ty != PortType::PointStream {
                    return Err(type_mismatch(
                        nid,
                        format!(
                            "node {nid}: expected PointStream input from {src}, got {}",
                            src_ty.as_str()
                        ),
                    ));
                }
            }
        }
    }

    let prototypes: Vec<String> = proto_set.into_iter().collect();
    let proto_index: BTreeMap<&str, u32> = prototypes
        .iter()
        .enumerate()
        .map(|(i, s)| (s.as_str(), i as u32))
        .collect();
    let topo_index: BTreeMap<&str, usize> =
        topo.iter().enumerate().map(|(i, &id)| (id, i)).collect();

    let mut compiled_nodes = Vec::with_capacity(topo.len());
    for &nid in &topo {
        let Some((mut kind, _)) = parsed_kinds.remove(nid) else {
            return Err(type_mismatch(
                nid,
                format!("node {nid}: missing parsed node"),
            ));
        };
        if let CompiledKind::Spawn {
            ref mut prototypes, ..
        } = kind
        {
            for (pid, _, gidx) in prototypes.iter_mut() {
                *gidx = proto_index[pid.as_str()];
            }
        }
        let mut ins = incoming[nid].clone();
        ins.sort_unstable();
        let input_indices = ins.into_iter().map(|s| topo_index[s]).collect();
        compiled_nodes.push(CompiledNode {
            id: nid.to_owned(),
            kind,
            inputs: input_indices,
        });
    }

    Ok(CompiledGraph {
        nodes: compiled_nodes,
        prototypes,
        referenced_layers,
        poisson_halo_m: max_poisson_halo,
    })
}

/// Computes canonical SHA-256 hex string of a serializable JSON value (ignoring `generated`).
pub fn hash_graph_definition(doc: &PcgGraphDoc) -> Result<String> {
    let stripped = PcgGraphDoc {
        nodes: doc.nodes.clone(),
        edges: doc.edges.clone(),
        generated: None,
    };
    hash_canonical_json(&stripped)
}

/// Computes canonical SHA-256 hex string of any serializable value with sorted keys.
pub fn hash_canonical_json<T: Serialize>(value: &T) -> Result<String> {
    let mut v = serde_json::to_value(value).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            "",
            format!("failed to serialize JSON: {e}"),
        )
    })?;
    v.sort_all_objects();
    let bytes = serde_json::to_vec(&v).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            "",
            format!("failed to encode JSON: {e}"),
        )
    })?;
    Ok(format!("{:x}", Sha256::digest(&bytes)))
}

/// Collects per-tile SHA-256 hashes of a terrain for incremental dirty-tile detection.
pub fn collect_terrain_tile_hashes(terrain: &TerrainData) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (k, v) in &terrain.composite_tiles {
        map.insert(format!("composite:{k}"), v.clone());
    }
    for (layer, mat) in &terrain.material_layers {
        for (k, v) in &mat.tiles {
            map.insert(format!("material:{layer}:{k}"), v.clone());
        }
    }
    map
}

/// Returns world rects `[min_x, min_y, max_x, max_y]` of all dirty terrain tiles expanded by `stencil_m`.
pub fn dirty_terrain_rects(
    terrain: &TerrainData,
    prev_hashes: &BTreeMap<String, String>,
    curr_hashes: &BTreeMap<String, String>,
    stencil_m: f64,
) -> Vec<[f64; 4]> {
    let mut dirty_tiles: BTreeSet<(u32, u32)> = BTreeSet::new();
    let keys: BTreeSet<&str> = prev_hashes
        .keys()
        .chain(curr_hashes.keys())
        .map(String::as_str)
        .collect();
    for key in keys {
        if prev_hashes.get(key) != curr_hashes.get(key) {
            let tile_str = key.rsplit(':').next().unwrap_or(key);
            if let Some(tile_xy) = formora_core::terrain::parse_tile_key(tile_str) {
                dirty_tiles.insert(tile_xy);
            }
        }
    }
    let origin = terrain.origin();
    let tile_m = (terrain.tile_quads() as f64) * terrain.spacing_m;
    dirty_tiles
        .into_iter()
        .map(|(tx, ty)| {
            let x0 = origin[0] + (tx as f64) * tile_m - stencil_m;
            let y0 = origin[1] + (ty as f64) * tile_m - stencil_m;
            let x1 = origin[0] + ((tx + 1) as f64) * tile_m + stencil_m;
            let y1 = origin[1] + ((ty + 1) as f64) * tile_m + stencil_m;
            [x0, y0, x1, y1]
        })
        .collect()
}

fn rects_overlap(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
}

/// One encoded chunk ready for content-addressed storage: `(chunk_xy, origin, count, bytes)`.
pub type EvaluatedChunk = ((i32, i32), [f64; 3], u32, Vec<u8>);

/// Evaluates all `chunks_to_eval` deterministically across `threads` workers.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_chunks(
    compiled: &CompiledGraph,
    surface: &SurfaceSampler,
    exclusion_shapes: &BTreeMap<String, ExclusionShapeDoc>,
    respect_exclusions: bool,
    seed: u64,
    chunk_size_m: f64,
    region_clip: Option<[f64; 4]>,
    chunks_to_eval: &[(i32, i32)],
    threads: usize,
    base_count: usize,
    instance_limit: usize,
) -> Result<Vec<EvaluatedChunk>> {
    // Verify named exclusion shapes exist before launching threads.
    for node in &compiled.nodes {
        if let CompiledKind::ExcludeShape {
            shape_id: Some(ref sid),
            ..
        } = node.kind
        {
            if sid != "*" && !exclusion_shapes.contains_key(sid) {
                return Err(Error::new(
                    Code::PcgNotFound,
                    format!("/nodes/{}/params/shape_id", node.id),
                    format!("node {}: exclusion shape {sid:?} does not exist", node.id),
                ));
            }
        }
    }

    let proto_count = compiled.prototypes.len() as u32;
    let total_counter = AtomicUsize::new(base_count);
    let exceeded = AtomicBool::new(false);

    let eval_one = |&(cx, cy): &(i32, i32)| -> Result<Option<EvaluatedChunk>> {
        if exceeded.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let ox = (cx as f64) * chunk_size_m;
        let oy = (cy as f64) * chunk_size_m;
        let chunk_rect = [ox, oy, ox + chunk_size_m, oy + chunk_size_m];
        let origin = [ox, oy, 0.0];

        let mut streams: Vec<Vec<PointState>> = vec![Vec::new(); compiled.nodes.len()];
        let mut records: Vec<InstanceRecord> = Vec::new();
        let all_exclusions: Vec<&ExclusionShapeDoc> = exclusion_shapes.values().collect();
        let all_excl_bounds: Vec<[f64; 4]> = all_exclusions.iter().map(|s| s.bounds()).collect();
        let chunk_overlaps_any_excl = respect_exclusions
            && all_excl_bounds
                .iter()
                .any(|&b| rects_overlap(chunk_rect, b));

        for (ni, node) in compiled.nodes.iter().enumerate() {
            match &node.kind {
                CompiledKind::SurfacePoints {
                    mode,
                    density,
                    min_distance_m,
                    seed_offset,
                } => {
                    let n_seed = hash_node_seed(seed, &node.id, *seed_offset);
                    let mut raw = match mode {
                        SurfaceMode::JitterGrid => {
                            generate_jitter_grid(n_seed, *density, surface.bounds(), chunk_rect)?
                        }
                        SurfaceMode::Poisson => {
                            generate_poisson(n_seed, *min_distance_m, surface.bounds(), chunk_rect)?
                        }
                    };
                    // Ownership filter: chunk owns half-open [ox, ox + S) x [oy, oy + S).
                    // Region filter: inclusive [rx0, rx1] x [ry0, ry1] if specified.
                    let mut pts = Vec::with_capacity(raw.len());
                    for mut p in raw.drain(..) {
                        if !(p.wx >= ox
                            && p.wx < ox + chunk_size_m
                            && p.wy >= oy
                            && p.wy < oy + chunk_size_m)
                        {
                            continue;
                        }
                        if let Some(rc) = region_clip {
                            if !(p.wx >= rc[0] && p.wx <= rc[2] && p.wy >= rc[1] && p.wy <= rc[3]) {
                                continue;
                            }
                        }
                        // Sample surface at chunk-relative f32-rounded position so downstream
                        // filters and external terrain.sample agree without quantization drift.
                        let sb = surface.bounds();
                        let rx = (p.wx - ox) as f32;
                        let ry = (p.wy - oy) as f32;
                        let sx = (ox + f64::from(rx)).clamp(sb[0], sb[2]);
                        let sy = (oy + f64::from(ry)).clamp(sb[1], sb[3]);
                        if let Some(hit) = surface.sample(sx, sy) {
                            p.wz = hit.height;
                            p.normal = hit.normal;
                            p.slope_degrees = hit.slope_degrees;
                            pts.push(p);
                        }
                    }
                    streams[ni] = pts;
                }
                CompiledKind::FilterSlope {
                    min_degrees,
                    max_degrees,
                } => {
                    let src = &streams[node.inputs[0]];
                    streams[ni] = src
                        .iter()
                        .copied()
                        .filter(|p| {
                            p.slope_degrees >= *min_degrees && p.slope_degrees <= *max_degrees
                        })
                        .collect();
                }
                CompiledKind::FilterHeight { min_m, max_m } => {
                    let src = &streams[node.inputs[0]];
                    streams[ni] = src
                        .iter()
                        .copied()
                        .filter(|p| p.wz >= *min_m && p.wz <= *max_m)
                        .collect();
                }
                CompiledKind::FilterLayer {
                    layer,
                    min_weight,
                    max_weight,
                } => {
                    let src = &streams[node.inputs[0]];
                    streams[ni] = src
                        .iter()
                        .copied()
                        .filter(|p| {
                            let w = surface.sample_layer(layer, p.wx, p.wy);
                            w >= *min_weight && w <= *max_weight
                        })
                        .collect();
                }
                CompiledKind::ExcludeShape { shape_id, shape } => {
                    let src = &streams[node.inputs[0]];
                    let named_shapes: Vec<&ExclusionShapeDoc> = match shape_id.as_deref() {
                        Some("*") => all_exclusions.clone(),
                        Some(id) => exclusion_shapes.get(id).into_iter().collect(),
                        None if shape.is_none() => all_exclusions.clone(),
                        None => Vec::new(),
                    };
                    streams[ni] = src
                        .iter()
                        .copied()
                        .filter(|p| {
                            let pt = [p.wx, p.wy];
                            if let Some(s) = shape {
                                if s.contains(pt) {
                                    return false;
                                }
                            }
                            !named_shapes.iter().any(|s| s.contains(pt))
                        })
                        .collect();
                }
                CompiledKind::NoiseDensity {
                    frequency,
                    octaves,
                    min_value,
                    max_value,
                    threshold,
                    seed_offset,
                } => {
                    let n_seed = hash_node_seed(seed, &node.id, *seed_offset);
                    let src = &streams[node.inputs[0]];
                    let mut out = Vec::with_capacity(src.len());
                    for &p in src {
                        let n = (0.5
                            * (fbm_2d(p.wx, p.wy, *frequency, *octaves, 1.0, n_seed) + 1.0))
                            .clamp(0.0, 1.0);
                        if let Some(th) = threshold {
                            if n < *th {
                                continue;
                            }
                        }
                        let prob = (min_value + (max_value - min_value) * n).clamp(0.0, 1.0);
                        let r = hash_point_f64(p.origin_seed ^ n_seed, p.cx, p.cy, p.k, 10);
                        if r < prob {
                            out.push(p);
                        }
                    }
                    streams[ni] = out;
                }
                CompiledKind::RandomTransform {
                    scale_min,
                    scale_max,
                    uniform_scale,
                    yaw_min_degrees,
                    yaw_max_degrees,
                    tilt_max_degrees,
                    seed_offset,
                } => {
                    let n_seed = hash_node_seed(seed, &node.id, *seed_offset);
                    let src = &streams[node.inputs[0]];
                    let mut out = src.clone();
                    for p in &mut out {
                        apply_random_transform(
                            p,
                            n_seed,
                            RandomTransformSpec {
                                scale_min: *scale_min,
                                scale_max: *scale_max,
                                uniform_scale: *uniform_scale,
                                yaw_min_degrees: *yaw_min_degrees,
                                yaw_max_degrees: *yaw_max_degrees,
                                tilt_max_degrees: *tilt_max_degrees,
                            },
                        );
                    }
                    streams[ni] = out;
                }
                CompiledKind::AlignToNormal { strength } => {
                    let src = &streams[node.inputs[0]];
                    let mut out = src.clone();
                    for p in &mut out {
                        let q_align = quat_align_z_to_normal(p.normal, *strength);
                        p.rotation = quat_normalize(quat_mul(q_align, p.rotation));
                    }
                    streams[ni] = out;
                }
                CompiledKind::Merge => {
                    let mut out = Vec::new();
                    for &inp in &node.inputs {
                        out.extend_from_slice(&streams[inp]);
                    }
                    streams[ni] = out;
                }
                CompiledKind::Spawn {
                    prototypes,
                    total_weight,
                    seed_offset,
                } => {
                    let n_seed = hash_node_seed(seed, &node.id, *seed_offset);
                    let src = &streams[node.inputs[0]];
                    for &p in src {
                        if chunk_overlaps_any_excl
                            && all_exclusions.iter().any(|s| s.contains([p.wx, p.wy]))
                        {
                            continue;
                        }
                        let pick = hash_point_f64(p.origin_seed ^ n_seed, p.cx, p.cy, p.k, 20)
                            * total_weight;
                        let mut proto_idx = prototypes.last().map(|x| x.2).unwrap_or(0);
                        for &(_, cum_w, gidx) in prototypes {
                            if pick < cum_w {
                                proto_idx = gidx;
                                break;
                            }
                        }
                        records.push(InstanceRecord {
                            position: [(p.wx - ox) as f32, (p.wy - oy) as f32, p.wz as f32],
                            rotation: [
                                p.rotation[0] as f32,
                                p.rotation[1] as f32,
                                p.rotation[2] as f32,
                                p.rotation[3] as f32,
                            ],
                            scale: [p.scale[0] as f32, p.scale[1] as f32, p.scale[2] as f32],
                            prototype_index: proto_idx,
                        });
                    }
                }
            }
        }

        if records.is_empty() {
            return Ok(None);
        }
        let new_total = total_counter
            .fetch_add(records.len(), Ordering::Relaxed)
            .saturating_add(records.len());
        if new_total > instance_limit {
            exceeded.store(true, Ordering::Relaxed);
            return Err(Error::new(
                Code::PcgInstanceLimit,
                "/instance_limit",
                format!("generated instances exceed instance_limit {instance_limit}"),
            )
            .hint("reduce density, shrink region, or raise --instance-limit"));
        }

        sort_canonical(&mut records);
        let bytes = encode_chunk(origin, proto_count, &records)?;
        Ok(Some(((cx, cy), origin, records.len() as u32, bytes)))
    };

    let worker_count = threads.max(1).min(chunks_to_eval.len().max(1));
    let mut results: Vec<Option<EvaluatedChunk>> = Vec::new();
    let mut first_err: Option<Error> = None;

    if worker_count <= 1 {
        results.reserve(chunks_to_eval.len());
        for c in chunks_to_eval {
            match eval_one(c) {
                Ok(v) => results.push(v),
                Err(e) => {
                    first_err = Some(e);
                    break;
                }
            }
        }
    } else {
        let next_idx = AtomicUsize::new(0);
        let chunk_slots: Vec<Result<Option<EvaluatedChunk>>> = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(worker_count);
            for _ in 0..worker_count {
                handles.push(scope.spawn(|| {
                    let mut local = Vec::new();
                    loop {
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        if idx >= chunks_to_eval.len() {
                            break;
                        }
                        let res = eval_one(&chunks_to_eval[idx]);
                        let is_err = res.is_err();
                        local.push((idx, res));
                        if is_err {
                            break;
                        }
                    }
                    local
                }));
            }
            let mut merged: Vec<(usize, Result<Option<EvaluatedChunk>>)> =
                Vec::with_capacity(chunks_to_eval.len());
            for h in handles {
                if let Ok(local) = h.join() {
                    merged.extend(local);
                }
            }
            merged.sort_by_key(|(idx, _)| *idx);
            merged.into_iter().map(|(_, r)| r).collect()
        });

        for r in chunk_slots {
            match r {
                Ok(v) => results.push(v),
                Err(e) => {
                    first_err = Some(e);
                    break;
                }
            }
        }
    }

    if let Some(err) = first_err {
        return Err(err);
    }
    if exceeded.load(Ordering::Relaxed) || total_counter.load(Ordering::Relaxed) > instance_limit {
        return Err(Error::new(
            Code::PcgInstanceLimit,
            "/instance_limit",
            format!("generated instances exceed instance_limit {instance_limit}"),
        ));
    }

    let mut out: Vec<EvaluatedChunk> = results.into_iter().flatten().collect();
    out.sort_by(|a, b| chunk_key(a.0.0, a.0.1).cmp(&chunk_key(b.0.0, b.0.1)));
    Ok(out)
}
