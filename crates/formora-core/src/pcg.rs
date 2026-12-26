//! PCG node graph documents, 2D exclusion shapes, chunked instance asset metadata,
//! and scene validation. See `docs/pcg.md`.
use crate::error::{Code, Error};
use crate::operation;
use crate::project::AssetId;
use crate::scene::{Result, Scene, fail, valid_id};
use core::f64::consts::PI;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Default per-generation instance limit.
pub const DEFAULT_INSTANCE_LIMIT: usize = 2_000_000;
/// Default spatial chunk edge length in meters.
pub const DEFAULT_CHUNK_SIZE_M: f64 = 64.0;
/// Maximum number of spatial chunks evaluated in one `pcg.generate` call.
pub const MAX_PCG_CHUNKS: u64 = 65_536;
/// Maximum permitted worker threads for `pcg.generate`.
pub const MAX_THREADS: usize = 32;
/// Number of synchronous rounds for local priority MIS Poisson dart-throwing.
pub const POISSON_ROUNDS: u32 = 4;
/// Deterministic candidates generated per Poisson grid cell.
pub const POISSON_CANDIDATES_PER_CELL: u32 = 4;
/// Binary magic bytes for content-addressed PCG chunk assets.
pub const PCG_CHUNK_MAGIC: [u8; 8] = *b"FMPCGC01";
/// Binary chunk header size in bytes.
pub const PCG_CHUNK_HEADER_LEN: usize = 48;
/// Binary record stride in bytes (`pos: [f32;3]`, `rot: [f32;4]`, `scale: [f32;3]`, `proto: u32`).
pub const PCG_INSTANCE_STRIDE: usize = 44;
/// Default page size for `pcg.query`.
pub const DEFAULT_QUERY_LIMIT: usize = 100;
/// Maximum page size for `pcg.query`.
pub const MAX_QUERY_LIMIT: usize = 10_000;

fn default_out_port() -> String {
    "out".into()
}

fn default_in_port() -> String {
    "in".into()
}

fn default_true() -> bool {
    true
}

/// Canonical 2D exclusion shape shared by PCG scattering and road generation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExclusionShapeDoc {
    /// Oriented 2D box centered at `center` with half-extents `[hx, hy]` in meters.
    Box {
        center: [f64; 2],
        half_extents: [f64; 2],
        #[serde(default)]
        yaw_degrees: f64,
    },
    /// 2D circle centered at `center` with radius in meters.
    Circle { center: [f64; 2], radius_m: f64 },
    /// Closed 2D polygon defined by at least 3 vertices in meters.
    Polygon { points: Vec<[f64; 2]> },
    /// Polyline corridor with constant `half_width_m` on each side of the centerline.
    #[serde(alias = "polyline")]
    Corridor {
        points: Vec<[f64; 2]>,
        half_width_m: f64,
    },
}

impl ExclusionShapeDoc {
    /// Validates shape geometry and finite numeric bounds.
    pub fn validate(&self, label: &str) -> Result<()> {
        match self {
            Self::Box {
                center,
                half_extents,
                yaw_degrees,
            } => {
                if !center[0].is_finite() || !center[1].is_finite() {
                    return fail(format!("{label}: box center must be finite"));
                }
                if !half_extents[0].is_finite()
                    || !half_extents[1].is_finite()
                    || half_extents[0] <= 0.0
                    || half_extents[1] <= 0.0
                {
                    return fail(format!(
                        "{label}: box half_extents must be finite and positive"
                    ));
                }
                if !yaw_degrees.is_finite() {
                    return fail(format!("{label}: box yaw_degrees must be finite"));
                }
            }
            Self::Circle { center, radius_m } => {
                if !center[0].is_finite() || !center[1].is_finite() {
                    return fail(format!("{label}: circle center must be finite"));
                }
                if !radius_m.is_finite() || *radius_m <= 0.0 {
                    return fail(format!(
                        "{label}: circle radius_m must be finite and positive"
                    ));
                }
            }
            Self::Polygon { points } => {
                if points.len() < 3 {
                    return fail(format!("{label}: polygon must have at least 3 points"));
                }
                for p in points {
                    if !p[0].is_finite() || !p[1].is_finite() {
                        return fail(format!("{label}: polygon points must be finite"));
                    }
                }
            }
            Self::Corridor {
                points,
                half_width_m,
            } => {
                if points.is_empty() {
                    return fail(format!("{label}: corridor must have at least 1 point"));
                }
                for p in points {
                    if !p[0].is_finite() || !p[1].is_finite() {
                        return fail(format!("{label}: corridor points must be finite"));
                    }
                }
                if !half_width_m.is_finite() || *half_width_m <= 0.0 {
                    return fail(format!(
                        "{label}: corridor half_width_m must be finite and positive"
                    ));
                }
            }
        }
        Ok(())
    }

    /// World-space `[min_x, min_y, max_x, max_y]` bounding box in meters.
    pub fn bounds(&self) -> [f64; 4] {
        match self {
            Self::Box {
                center,
                half_extents,
                yaw_degrees,
            } => {
                let rad = yaw_degrees * (PI / 180.0);
                let c = libm::cos(rad).abs();
                let s = libm::sin(rad).abs();
                let ex = c * half_extents[0] + s * half_extents[1];
                let ey = s * half_extents[0] + c * half_extents[1];
                [
                    center[0] - ex,
                    center[1] - ey,
                    center[0] + ex,
                    center[1] + ey,
                ]
            }
            Self::Circle { center, radius_m } => [
                center[0] - radius_m,
                center[1] - radius_m,
                center[0] + radius_m,
                center[1] + radius_m,
            ],
            Self::Polygon { points } => {
                let mut min_x = f64::INFINITY;
                let mut min_y = f64::INFINITY;
                let mut max_x = f64::NEG_INFINITY;
                let mut max_y = f64::NEG_INFINITY;
                for p in points {
                    min_x = min_x.min(p[0]);
                    min_y = min_y.min(p[1]);
                    max_x = max_x.max(p[0]);
                    max_y = max_y.max(p[1]);
                }
                [min_x, min_y, max_x, max_y]
            }
            Self::Corridor {
                points,
                half_width_m,
            } => {
                let mut min_x = f64::INFINITY;
                let mut min_y = f64::INFINITY;
                let mut max_x = f64::NEG_INFINITY;
                let mut max_y = f64::NEG_INFINITY;
                for p in points {
                    min_x = min_x.min(p[0]);
                    min_y = min_y.min(p[1]);
                    max_x = max_x.max(p[0]);
                    max_y = max_y.max(p[1]);
                }
                [
                    min_x - half_width_m,
                    min_y - half_width_m,
                    max_x + half_width_m,
                    max_y + half_width_m,
                ]
            }
        }
    }

    /// Returns `true` if world `(x, y)` lies inside or on the boundary of this shape.
    pub fn contains(&self, point: [f64; 2]) -> bool {
        let [px, py] = point;
        match self {
            Self::Box {
                center,
                half_extents,
                yaw_degrees,
            } => {
                let dx = px - center[0];
                let dy = py - center[1];
                let rad = -yaw_degrees * (PI / 180.0);
                let c = libm::cos(rad);
                let s = libm::sin(rad);
                let lx = c * dx - s * dy;
                let ly = s * dx + c * dy;
                lx.abs() <= half_extents[0] && ly.abs() <= half_extents[1]
            }
            Self::Circle { center, radius_m } => {
                libm::hypot(px - center[0], py - center[1]) <= *radius_m
            }
            Self::Polygon { points } => point_in_polygon(point, points),
            Self::Corridor {
                points,
                half_width_m,
            } => {
                if points.len() == 1 {
                    return libm::hypot(px - points[0][0], py - points[0][1]) <= *half_width_m;
                }
                let hw_sq = half_width_m * half_width_m;
                points
                    .windows(2)
                    .any(|w| point_segment_dist_sq(point, w[0], w[1]) <= hw_sq)
            }
        }
    }
}

fn point_segment_dist_sq(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let abx = b[0] - a[0];
    let aby = b[1] - a[1];
    let len_sq = abx * abx + aby * aby;
    if len_sq <= 1e-24 {
        let dx = p[0] - a[0];
        let dy = p[1] - a[1];
        return dx * dx + dy * dy;
    }
    let t = (((p[0] - a[0]) * abx + (p[1] - a[1]) * aby) / len_sq).clamp(0.0, 1.0);
    let cx = a[0] + t * abx;
    let cy = a[1] + t * aby;
    let dx = p[0] - cx;
    let dy = p[1] - cy;
    dx * dx + dy * dy
}

fn point_in_polygon(p: [f64; 2], poly: &[[f64; 2]]) -> bool {
    let [px, py] = p;
    let mut inside = false;
    let n = poly.len();
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        if point_segment_dist_sq(p, a, b) <= 1e-18 {
            return true;
        }
        let cond = (a[1] > py) != (b[1] > py);
        if cond {
            let x_int = a[0] + (py - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
            if px < x_int {
                inside = !inside;
            }
        }
    }
    inside
}

/// Source surface kind recorded on a generated PCG graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PcgSourceKind {
    Terrain,
    Entity,
    Mesh,
}

/// One node inside a PCG DAG.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PcgNodeDoc {
    /// Node identifier unique within the graph.
    pub id: String,
    /// Node type name (e.g. `"surface_points"`, `"filter_slope"`, `"spawn"`).
    #[serde(rename = "type", alias = "kind")]
    pub kind: String,
    /// Node-specific JSON parameters.
    #[serde(default)]
    pub params: Value,
}

/// One directed edge inside a PCG DAG.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PcgEdgeDoc {
    /// Source node ID.
    pub from: String,
    /// Source port name. Defaults to `"out"`.
    #[serde(default = "default_out_port")]
    pub from_port: String,
    /// Destination node ID.
    pub to: String,
    /// Destination port name. Defaults to `"in"`.
    #[serde(default = "default_in_port")]
    pub to_port: String,
}

/// Reference to one content-addressed binary PCG chunk asset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PcgChunkRef {
    /// SHA-256 asset hash in `assets/`.
    pub asset: String,
    /// World `f64` origin `[ox, oy, 0.0]` of this chunk in meters.
    pub origin: [f64; 3],
    /// Number of instances stored in this chunk asset.
    pub count: u32,
}

/// Metadata stored in `project.json` for the latest `pcg.generate` output of a graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PcgGeneratedDoc {
    /// Source surface kind (`terrain`, `entity`, or `mesh`).
    pub source_kind: PcgSourceKind,
    /// Source terrain, entity, or mesh asset ID.
    pub source_id: String,
    /// Seed used during generation.
    pub seed: u64,
    /// Optional inclusive region clip used during generation (`None` for full surface).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<[f64; 4]>,
    /// Chunk size in meters.
    pub chunk_size_m: f64,
    /// Whether `scene.exclusion_shapes` were applied automatically.
    #[serde(default = "default_true")]
    pub respect_exclusions: bool,
    /// SHA-256 digest of the graph definition at generation time.
    pub graph_hash: String,
    /// SHA-256 digest of `scene.exclusion_shapes` at generation time.
    pub exclusions_hash: String,
    /// Maximum node influence radius in meters reported at generation time.
    pub max_influence_radius_m: f64,
    /// Ordered list of prototype IDs indexed by `prototype_index` in chunk records.
    pub prototypes: Vec<String>,
    /// Total instance count across all chunks.
    pub total_instances: u64,
    /// Per-chunk asset references keyed by `"cx,cy"`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub chunks: BTreeMap<String, PcgChunkRef>,
    /// Terrain tile hashes used during the last generation, for incremental dirty detection.
    /// Keyed by `"composite:tx,ty"` or `"material:<layer>:tx,ty"`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub terrain_tile_hashes: BTreeMap<String, String>,
}

/// One PCG graph stored in `Scene::pcg_graphs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PcgGraphDoc {
    /// DAG nodes.
    pub nodes: Vec<PcgNodeDoc>,
    /// Directed edges between nodes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<PcgEdgeDoc>,
    /// Latest generation output metadata and chunk asset references.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated: Option<PcgGeneratedDoc>,
}

/// Canonical chunk key for signed chunk indices `(cx, cy)`.
pub fn chunk_key(cx: i32, cy: i32) -> String {
    format!("{cx},{cy}")
}

/// Parses a canonical `"cx,cy"` chunk key.
pub fn parse_chunk_key(key: &str) -> Option<(i32, i32)> {
    let (xs, ys) = key.split_once(',')?;
    if xs.is_empty() || ys.is_empty() {
        return None;
    }
    let cx: i32 = xs.parse().ok()?;
    let cy: i32 = ys.parse().ok()?;
    if chunk_key(cx, cy) != key {
        return None;
    }
    Some((cx, cy))
}

/// Validates a PCG graph or node ID using standard scene identifier rules.
pub fn check_id(path: &str, id: &str) -> operation::Result<()> {
    if !valid_id(id) {
        return Err(Error::new(
            Code::PcgInvalidParameter,
            path,
            format!("invalid PCG identifier: {id:?}"),
        )
        .hint("use 1 to 128 characters from A-Z, a-z, 0-9, _ or -"));
    }
    Ok(())
}

/// Validates all exclusion shapes and PCG graphs in `scene`.
pub fn validate(scene: &Scene) -> Result<()> {
    for (id, shape) in &scene.exclusion_shapes {
        if !valid_id(id) {
            return fail(format!("invalid exclusion shape ID: {id}"));
        }
        shape.validate(&format!("exclusion_shape {id}"))?;
    }
    for (id, graph) in &scene.pcg_graphs {
        if !valid_id(id) {
            return fail(format!("invalid PCG graph ID: {id}"));
        }
        let mut node_ids = BTreeSet::new();
        for node in &graph.nodes {
            if !valid_id(&node.id) {
                return fail(format!("pcg_graph {id}: invalid node ID {:?}", node.id));
            }
            if !node_ids.insert(node.id.as_str()) {
                return fail(format!("pcg_graph {id}: duplicate node ID {:?}", node.id));
            }
            if node.kind.trim().is_empty() {
                return fail(format!("pcg_graph {id}: node {} has empty type", node.id));
            }
        }
        for edge in &graph.edges {
            if !node_ids.contains(edge.from.as_str()) {
                return fail(format!(
                    "pcg_graph {id}: edge references missing source node {:?}",
                    edge.from
                ));
            }
            if !node_ids.contains(edge.to.as_str()) {
                return fail(format!(
                    "pcg_graph {id}: edge references missing target node {:?}",
                    edge.to
                ));
            }
        }
        if let Some(gen_doc) = &graph.generated {
            if let Some(r) = gen_doc.region {
                if !r.iter().all(|v| v.is_finite()) || r[0] >= r[2] || r[1] >= r[3] {
                    return fail(format!("pcg_graph {id}: invalid generation region"));
                }
            }
            if !gen_doc.chunk_size_m.is_finite() || gen_doc.chunk_size_m <= 0.0 {
                return fail(format!("pcg_graph {id}: chunk_size_m must be positive"));
            }
            if !gen_doc.max_influence_radius_m.is_finite() || gen_doc.max_influence_radius_m < 0.0 {
                return fail(format!(
                    "pcg_graph {id}: max_influence_radius_m must be non-negative"
                ));
            }
            let mut sum = 0_u64;
            for (ck, cref) in &gen_doc.chunks {
                if parse_chunk_key(ck).is_none() {
                    return fail(format!("pcg_graph {id}: invalid chunk key {ck:?}"));
                }
                if cref.asset.parse::<AssetId>().is_err() {
                    return fail(format!(
                        "pcg_graph {id}: invalid chunk asset hash {:?} at {ck}",
                        cref.asset
                    ));
                }
                if !cref.origin.iter().all(|v| v.is_finite()) {
                    return fail(format!("pcg_graph {id}: non-finite chunk origin at {ck}"));
                }
                sum = sum.saturating_add(u64::from(cref.count));
            }
            if sum != gen_doc.total_instances {
                return fail(format!(
                    "pcg_graph {id}: total_instances {} does not match chunk sum {sum}",
                    gen_doc.total_instances
                ));
            }
        }
    }
    Ok(())
}

/// Visits entity/mesh references held by generated PCG graphs.
pub(crate) fn visit_references<'a>(
    scene: &'a Scene,
    visit: &mut impl FnMut(crate::references::Referrer<'a>, crate::references::Named, &'a str),
) {
    for (id, graph) in &scene.pcg_graphs {
        if let Some(gen_doc) = &graph.generated {
            match gen_doc.source_kind {
                PcgSourceKind::Entity => {
                    visit(
                        crate::references::Referrer::PcgGraph(id),
                        crate::references::Named::Entity,
                        &gen_doc.source_id,
                    );
                }
                PcgSourceKind::Mesh => {
                    visit(
                        crate::references::Referrer::PcgGraph(id),
                        crate::references::Named::Mesh,
                        &gen_doc.source_id,
                    );
                }
                PcgSourceKind::Terrain => {}
            }
        }
    }
}

/// Mutable reference visitor for `scene.rename`.
pub(crate) fn visit_references_mut(
    scene: &mut Scene,
    mut visit: impl FnMut(crate::references::Referrer<'_>, crate::references::Named, &mut String),
) {
    for (id, graph) in &mut scene.pcg_graphs {
        if let Some(gen_doc) = &mut graph.generated {
            match gen_doc.source_kind {
                PcgSourceKind::Entity => {
                    visit(
                        crate::references::Referrer::PcgGraph(id),
                        crate::references::Named::Entity,
                        &mut gen_doc.source_id,
                    );
                }
                PcgSourceKind::Mesh => {
                    visit(
                        crate::references::Referrer::PcgGraph(id),
                        crate::references::Named::Mesh,
                        &mut gen_doc.source_id,
                    );
                }
                PcgSourceKind::Terrain => {}
            }
        }
    }
}
