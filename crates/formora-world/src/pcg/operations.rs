//! Registered PCG operations: `pcg.graph_set`, `pcg.generate`, `pcg.query`, and `pcg.clear`.
use super::{
    collect_terrain_tile_hashes, compile_graph, dirty_terrain_rects, evaluate_chunks,
    hash_canonical_json, hash_graph_definition,
};
use crate::pcg::storage::decode_chunk;
use crate::pcg::surface::SurfaceSampler;
use formora_core::error::{Code, Error};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::pcg::{
    DEFAULT_CHUNK_SIZE_M, DEFAULT_INSTANCE_LIMIT, DEFAULT_QUERY_LIMIT, MAX_PCG_CHUNKS,
    MAX_QUERY_LIMIT, MAX_THREADS, PcgChunkRef, PcgEdgeDoc, PcgGeneratedDoc, PcgGraphDoc,
    PcgNodeDoc, PcgSourceKind, check_id, chunk_key, parse_chunk_key,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

/// Registers all `pcg.*` operations with `registry`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let base_land = || {
        (
            "terrain.create",
            json!({
                "id": "land",
                "size_m": 128.0,
                "spacing_m": 2.0,
                "tile_samples": 65,
                "noise": "fbm",
                "amplitude_m": 10.0,
                "seed": 7
            }),
        )
    };
    let base_graph = || {
        (
            "pcg.graph_set",
            json!({
                "graph": "forest",
                "nodes": [
                    {"id": "pts", "type": "surface_points", "params": {"mode": "jitter_grid", "density": 0.01}},
                    {"id": "sp", "type": "spawn", "params": {"prototypes": [{"id": "tree", "weight": 1.0}]}}
                ],
                "edges": [{"from": "pts", "to": "sp"}]
            }),
        )
    };
    let base_gen = || {
        (
            "pcg.generate",
            json!({
                "graph": "forest",
                "terrain": "land",
                "seed": 7
            }),
        )
    };

    for op in [
        Operation::edit(
            "pcg.graph_set",
            "Create or replace a PCG DAG after cycle and port-type validation",
            graph_set_op,
        )
        .example(json!({
            "graph": "forest",
            "nodes": [
                {"id": "pts", "type": "surface_points", "params": {"mode": "jitter_grid", "density": 0.01}},
                {"id": "sp", "type": "spawn", "params": {"prototypes": [{"id": "tree", "weight": 1.0}]}}
            ],
            "edges": [{"from": "pts", "to": "sp"}]
        })),
        Operation::edit(
            "pcg.generate",
            "Evaluate a PCG graph over a terrain or mesh and store chunked instance assets",
            generate_op,
        )
        .example_after([base_land(), base_graph()], json!({
            "graph": "forest",
            "terrain": "land",
            "seed": 7
        })),
        Operation::query(
            "pcg.query",
            "Query generated PCG instances and stats by region and prototype with pagination",
            query_op,
        )
        .example_after([base_land(), base_graph(), base_gen()], json!({
            "graph": "forest",
            "limit": 10
        })),
        Operation::edit(
            "pcg.clear",
            "Remove generated chunk assets and metadata for a PCG graph",
            clear_op,
        )
        .example_after([base_land(), base_graph(), base_gen()], json!({
            "graph": "forest"
        })),
    ] {
        registry.add(op)?;
    }
    Ok(())
}

fn default_chunk_size() -> f64 {
    DEFAULT_CHUNK_SIZE_M
}

fn default_true() -> bool {
    true
}

fn default_threads() -> usize {
    1
}

fn default_instance_limit() -> usize {
    DEFAULT_INSTANCE_LIMIT
}

fn default_query_limit() -> usize {
    DEFAULT_QUERY_LIMIT
}

fn invalid(path: impl Into<String>, message: impl Into<String>) -> Error {
    Error::new(Code::PcgInvalidParameter, path, message)
}

fn validate_region(region: [f64; 4]) -> Result<[f64; 4]> {
    if !region.iter().all(|v| v.is_finite()) {
        return Err(invalid("/region", "region bounds must be finite"));
    }
    if region[0] >= region[2] || region[1] >= region[3] {
        return Err(invalid(
            "/region",
            "region must satisfy min_x < max_x and min_y < max_y",
        ));
    }
    Ok(region)
}

fn chunk_indices_covering(rect: [f64; 4], chunk_size_m: f64) -> Result<Vec<(i32, i32)>> {
    let cx0_f = libm::floor(rect[0] / chunk_size_m);
    let cx1_f = libm::floor(rect[2] / chunk_size_m);
    let cy0_f = libm::floor(rect[1] / chunk_size_m);
    let cy1_f = libm::floor(rect[3] / chunk_size_m);
    let min_i = f64::from(i32::MIN);
    let max_i = f64::from(i32::MAX);
    if !cx0_f.is_finite()
        || !cx1_f.is_finite()
        || !cy0_f.is_finite()
        || !cy1_f.is_finite()
        || cx0_f < min_i
        || cx1_f > max_i
        || cy0_f < min_i
        || cy1_f > max_i
    {
        return Err(invalid(
            "/chunk_size_m",
            "chunk_size_m produces chunk coordinates outside i32 range",
        )
        .hint("increase chunk_size_m or shrink region"));
    }
    let nx_f = cx1_f - cx0_f + 1.0;
    let ny_f = cy1_f - cy0_f + 1.0;
    if nx_f <= 0.0 || ny_f <= 0.0 {
        return Ok(Vec::new());
    }
    let max_chunks_f = MAX_PCG_CHUNKS as f64;
    if nx_f > max_chunks_f || ny_f > max_chunks_f {
        return Err(invalid(
            "/chunk_size_m",
            format!("chunk grid exceeds maximum of {MAX_PCG_CHUNKS} chunks"),
        )
        .hint("increase chunk_size_m or shrink region"));
    }
    let nx = nx_f as u64;
    let ny = ny_f as u64;
    let total = nx.checked_mul(ny).ok_or_else(|| {
        invalid(
            "/chunk_size_m",
            format!("chunk grid count overflows u64 (limit {MAX_PCG_CHUNKS})"),
        )
    })?;
    if total > MAX_PCG_CHUNKS {
        return Err(invalid(
            "/chunk_size_m",
            format!("requested chunk grid has {total} chunks, exceeding limit {MAX_PCG_CHUNKS}"),
        )
        .hint("increase chunk_size_m or shrink region"));
    }
    let cx0 = cx0_f as i32;
    let cx1 = cx1_f as i32;
    let cy0 = cy0_f as i32;
    let cy1 = cy1_f as i32;
    let mut out = Vec::with_capacity(total as usize);
    for cy in cy0..=cy1 {
        for cx in cx0..=cx1 {
            out.push((cx, cy));
        }
    }
    Ok(out)
}

fn rects_overlap(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
}

// ---- pcg.graph_set ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GraphSetInput {
    /// PCG graph ID.
    graph: String,
    /// DAG nodes.
    nodes: Vec<PcgNodeDoc>,
    /// Directed edges connecting node outputs to inputs.
    #[serde(default)]
    edges: Vec<PcgEdgeDoc>,
}

#[derive(Serialize, JsonSchema)]
struct GraphSetOutput {
    graph: String,
    node_count: usize,
    edge_count: usize,
    prototypes: Vec<String>,
    max_influence_radius_m: f64,
}

fn graph_set_op(cx: &mut EditContext, input: GraphSetInput) -> Result<GraphSetOutput> {
    check_id("/graph", &input.graph)?;
    let doc = PcgGraphDoc {
        nodes: input.nodes,
        edges: input.edges,
        generated: None,
    };
    let compiled = compile_graph(&doc)?;
    let node_count = doc.nodes.len();
    let edge_count = doc.edges.len();
    let prototypes = compiled.prototypes.clone();
    let max_influence_radius_m = compiled.poisson_halo_m;
    cx.scene_mut().pcg_graphs.insert(input.graph.clone(), doc);
    Ok(GraphSetOutput {
        graph: input.graph,
        node_count,
        edge_count,
        prototypes,
        max_influence_radius_m,
    })
}

// ---- pcg.generate ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GenerateInput {
    /// PCG graph ID.
    graph: String,
    /// Target terrain ID (mutually exclusive with `mesh`).
    terrain: Option<String>,
    /// Target scene entity or mesh asset ID (mutually exclusive with `terrain`).
    mesh: Option<String>,
    /// Explicit PRNG seed. Defaults to 0.
    #[serde(default)]
    seed: u64,
    /// Optional inclusive world region `[min_x, min_y, max_x, max_y]` in meters.
    region: Option<[f64; 4]>,
    /// Spatial chunk edge length in meters. Defaults to 64.0.
    #[serde(default = "default_chunk_size")]
    chunk_size_m: f64,
    /// Worker thread count (`1..=32`). Defaults to 1.
    #[serde(default = "default_threads")]
    threads: usize,
    /// Maximum total generated instances before aborting without writes. Defaults to 2,000,000.
    #[serde(default = "default_instance_limit")]
    instance_limit: usize,
    /// Automatically exclude all `scene.exclusion_shapes`. Defaults to true.
    #[serde(default = "default_true")]
    respect_exclusions: bool,
}

#[derive(Serialize, JsonSchema)]
struct GenerateOutput {
    graph: String,
    source_kind: PcgSourceKind,
    source_id: String,
    seed: u64,
    chunk_size_m: f64,
    chunk_count: usize,
    recomputed_chunks: usize,
    reused_chunks: usize,
    instance_count: u64,
    max_influence_radius_m: f64,
    prototypes: Vec<String>,
    prototype_counts: BTreeMap<String, u64>,
}

fn generate_op(cx: &mut EditContext, input: GenerateInput) -> Result<GenerateOutput> {
    check_id("/graph", &input.graph)?;
    if !input.chunk_size_m.is_finite() || input.chunk_size_m <= 0.0 {
        return Err(invalid(
            "/chunk_size_m",
            "chunk_size_m must be finite and positive",
        ));
    }
    if input.threads == 0 || input.threads > MAX_THREADS {
        return Err(invalid(
            "/threads",
            format!("threads must be between 1 and {MAX_THREADS}"),
        ));
    }
    let region_clip = match input.region {
        Some(r) => Some(validate_region(r)?),
        None => None,
    };
    match (&input.terrain, &input.mesh) {
        (Some(_), Some(_)) => {
            return Err(invalid("/mesh", "specify either terrain or mesh, not both"));
        }
        (None, None) => {
            return Err(invalid("", "specify either terrain or mesh"));
        }
        _ => {}
    }

    let graph_doc = cx
        .scene()
        .pcg_graphs
        .get(&input.graph)
        .cloned()
        .ok_or_else(|| {
            Error::new(
                Code::PcgNotFound,
                "/graph",
                format!("PCG graph {:?} does not exist", input.graph),
            )
            .hint("create a graph first with pcg.graph_set")
        })?;
    let compiled = compile_graph(&graph_doc)?;
    let graph_hash = hash_graph_definition(&graph_doc)?;
    let exclusion_shapes = cx.scene().exclusion_shapes.clone();
    let exclusions_hash = hash_canonical_json(&exclusion_shapes)?;

    let (source_kind, source_id, surface, terrain_tile_hashes) = match (&input.terrain, &input.mesh)
    {
        (Some(tid), None) => {
            let terrain = cx.scene().terrains.get(tid).cloned().ok_or_else(|| {
                Error::new(
                    Code::PcgNotFound,
                    "/terrain",
                    format!("terrain {tid:?} does not exist"),
                )
            })?;
            let sampler =
                SurfaceSampler::from_terrain(tid, &terrain, &compiled.referenced_layers, &|id| {
                    cx.asset(id)
                })?;
            let hashes = collect_terrain_tile_hashes(&terrain);
            (PcgSourceKind::Terrain, tid.clone(), sampler, hashes)
        }
        (None, Some(mid)) => {
            let (kind, sampler) = SurfaceSampler::from_mesh_or_entity(cx.scene(), mid)?;
            (kind, mid.clone(), sampler, BTreeMap::new())
        }
        (Some(_), Some(_)) => {
            return Err(invalid("/mesh", "specify either terrain or mesh, not both"));
        }
        (None, None) => {
            return Err(invalid("", "specify either terrain or mesh"));
        }
    };

    let surf_bounds = surface.bounds();
    let terrain_stencil_m = surface.terrain_stencil_m();
    let max_influence_radius_m = compiled.poisson_halo_m.max(terrain_stencil_m);

    // Determine whether we can incrementally reuse unchanged chunks from the previous generation.
    let eval_rect = region_clip.unwrap_or(surf_bounds);
    let all_chunks = chunk_indices_covering(eval_rect, input.chunk_size_m)?;

    let mut reused_chunks_map: BTreeMap<String, PcgChunkRef> = BTreeMap::new();
    let mut chunks_to_eval: Vec<(i32, i32)> = Vec::new();
    let mut base_count = 0_usize;

    let can_incremental = region_clip.is_none()
        && source_kind == PcgSourceKind::Terrain
        && graph_doc.generated.as_ref().is_some_and(|g| {
            g.region.is_none()
                && g.source_kind == source_kind
                && g.source_id == source_id
                && g.seed == input.seed
                && (g.chunk_size_m - input.chunk_size_m).abs() == 0.0
                && g.respect_exclusions == input.respect_exclusions
                && g.graph_hash == graph_hash
                && g.exclusions_hash == exclusions_hash
        });

    if can_incremental {
        if let (Some(prev), Some(terrain)) = (
            graph_doc.generated.as_ref(),
            cx.scene().terrains.get(&source_id),
        ) {
            let dirty_rects = dirty_terrain_rects(
                terrain,
                &prev.terrain_tile_hashes,
                &terrain_tile_hashes,
                terrain_stencil_m,
            );
            for &(c_x, c_y) in &all_chunks {
                let ox = (c_x as f64) * input.chunk_size_m;
                let oy = (c_y as f64) * input.chunk_size_m;
                let crect = [ox, oy, ox + input.chunk_size_m, oy + input.chunk_size_m];
                let is_dirty = dirty_rects.iter().any(|&dr| rects_overlap(crect, dr));
                if is_dirty {
                    chunks_to_eval.push((c_x, c_y));
                } else {
                    let ck = chunk_key(c_x, c_y);
                    if let Some(cref) = prev.chunks.get(&ck) {
                        base_count = base_count.saturating_add(cref.count as usize);
                        reused_chunks_map.insert(ck, cref.clone());
                    }
                }
            }
        } else {
            chunks_to_eval = all_chunks;
        }
    } else {
        chunks_to_eval = all_chunks;
    }

    if base_count > input.instance_limit {
        return Err(Error::new(
            Code::PcgInstanceLimit,
            "/instance_limit",
            format!(
                "generated instances exceed instance_limit {}",
                input.instance_limit
            ),
        ));
    }

    let recomputed_count = chunks_to_eval.len();
    let reused_count = reused_chunks_map.len();
    let evaluated = evaluate_chunks(
        &compiled,
        &surface,
        &exclusion_shapes,
        input.respect_exclusions,
        input.seed,
        input.chunk_size_m,
        region_clip,
        &chunks_to_eval,
        input.threads,
        base_count,
        input.instance_limit,
    )?;

    // Only commit assets and mutate the scene after ALL chunks succeed within instance_limit.
    let mut final_chunks = reused_chunks_map;
    for ((c_x, c_y), origin, count, bytes) in evaluated {
        let asset_id = cx.add_asset(bytes)?;
        final_chunks.insert(
            chunk_key(c_x, c_y),
            PcgChunkRef {
                asset: asset_id.to_string(),
                origin,
                count,
            },
        );
    }

    let total_instances: u64 = final_chunks.values().map(|c| u64::from(c.count)).sum();
    let chunk_count = final_chunks.len();

    // Tally prototype counts from final chunk assets for the summary output.
    let mut prototype_counts: BTreeMap<String, u64> = BTreeMap::new();
    for proto in &compiled.prototypes {
        prototype_counts.insert(proto.clone(), 0);
    }
    for (ck, cref) in &final_chunks {
        let id = cref.asset.parse()?;
        let bytes = cx.asset(&id)?;
        let (_, _, recs) = decode_chunk(&bytes, ck)?;
        for r in recs {
            if let Some(name) = compiled.prototypes.get(r.prototype_index as usize) {
                *prototype_counts.entry(name.clone()).or_default() += 1;
            }
        }
    }

    let generated = PcgGeneratedDoc {
        source_kind,
        source_id: source_id.clone(),
        seed: input.seed,
        region: region_clip,
        chunk_size_m: input.chunk_size_m,
        respect_exclusions: input.respect_exclusions,
        graph_hash,
        exclusions_hash,
        max_influence_radius_m,
        prototypes: compiled.prototypes.clone(),
        total_instances,
        chunks: final_chunks,
        terrain_tile_hashes,
    };

    if let Some(g) = cx.scene_mut().pcg_graphs.get_mut(&input.graph) {
        g.generated = Some(generated);
    }

    Ok(GenerateOutput {
        graph: input.graph,
        source_kind,
        source_id,
        seed: input.seed,
        chunk_size_m: input.chunk_size_m,
        chunk_count,
        recomputed_chunks: recomputed_count,
        reused_chunks: reused_count,
        instance_count: total_instances,
        max_influence_radius_m,
        prototypes: compiled.prototypes,
        prototype_counts,
    })
}

// ---- pcg.query ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct QueryInput {
    /// PCG graph ID.
    graph: String,
    /// Optional inclusive world region `[min_x, min_y, max_x, max_y]` in meters.
    region: Option<[f64; 4]>,
    /// Optional prototype ID filter.
    prototype: Option<String>,
    /// Starting result offset for pagination. Defaults to 0.
    #[serde(default)]
    offset: usize,
    /// Maximum instances returned (`0..=10_000`). Defaults to 100.
    #[serde(default = "default_query_limit")]
    limit: usize,
}

#[derive(Serialize, JsonSchema)]
struct QueriedInstance {
    position: [f64; 3],
    rotation: [f32; 4],
    scale: [f32; 3],
    prototype: String,
    chunk: String,
}

#[derive(Serialize, JsonSchema)]
struct QueryOutput {
    graph: String,
    total: u64,
    offset: usize,
    limit: usize,
    chunk_count: usize,
    prototype_counts: BTreeMap<String, u64>,
    instances: Vec<QueriedInstance>,
}

fn query_op(cx: &mut QueryContext, input: QueryInput) -> Result<QueryOutput> {
    check_id("/graph", &input.graph)?;
    if input.limit > MAX_QUERY_LIMIT {
        return Err(invalid(
            "/limit",
            format!("limit must be <= {MAX_QUERY_LIMIT}"),
        ));
    }
    let region = match input.region {
        Some(r) => Some(validate_region(r)?),
        None => None,
    };

    let scene = cx.scene()?;
    let graph = scene.pcg_graphs.get(&input.graph).ok_or_else(|| {
        Error::new(
            Code::PcgNotFound,
            "/graph",
            format!("PCG graph {:?} does not exist", input.graph),
        )
    })?;
    let Some(gen_doc) = &graph.generated else {
        return Ok(QueryOutput {
            graph: input.graph,
            total: 0,
            offset: input.offset,
            limit: input.limit,
            chunk_count: 0,
            prototype_counts: BTreeMap::new(),
            instances: Vec::new(),
        });
    };

    let proto_filter_idx: Option<u32> = if let Some(ref name) = input.prototype {
        match gen_doc.prototypes.iter().position(|p| p == name) {
            Some(i) => Some(i as u32),
            None => {
                return Ok(QueryOutput {
                    graph: input.graph,
                    total: 0,
                    offset: input.offset,
                    limit: input.limit,
                    chunk_count: gen_doc.chunks.len(),
                    prototype_counts: BTreeMap::new(),
                    instances: Vec::new(),
                });
            }
        }
    } else {
        None
    };

    let mut matched_total = 0_u64;
    let mut prototype_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut instances = Vec::new();
    let mut matched_chunks: BTreeSet<String> = BTreeSet::new();

    for (ck, cref) in &gen_doc.chunks {
        if let Some(rc) = region {
            if let Some((c_x, c_y)) = parse_chunk_key(ck) {
                let ox = (c_x as f64) * gen_doc.chunk_size_m;
                let oy = (c_y as f64) * gen_doc.chunk_size_m;
                let crect = [ox, oy, ox + gen_doc.chunk_size_m, oy + gen_doc.chunk_size_m];
                if !rects_overlap(crect, rc) {
                    continue;
                }
            }
        }
        let asset_id = cref.asset.parse()?;
        let bytes = cx.asset(&asset_id)?;
        let (origin, _, recs) = decode_chunk(&bytes, ck)?;
        for r in recs {
            if proto_filter_idx.is_some_and(|idx| r.prototype_index != idx) {
                continue;
            }
            let wx = origin[0] + f64::from(r.position[0]);
            let wy = origin[1] + f64::from(r.position[1]);
            let wz = origin[2] + f64::from(r.position[2]);
            if let Some(rc) = region {
                if !(wx >= rc[0] && wx <= rc[2] && wy >= rc[1] && wy <= rc[3]) {
                    continue;
                }
            }
            let proto_name = gen_doc
                .prototypes
                .get(r.prototype_index as usize)
                .cloned()
                .unwrap_or_default();
            *prototype_counts.entry(proto_name.clone()).or_default() += 1;
            matched_chunks.insert(ck.clone());
            if matched_total >= (input.offset as u64) && instances.len() < input.limit {
                instances.push(QueriedInstance {
                    position: [wx, wy, wz],
                    rotation: r.rotation,
                    scale: r.scale,
                    prototype: proto_name,
                    chunk: ck.clone(),
                });
            }
            matched_total += 1;
        }
    }

    Ok(QueryOutput {
        graph: input.graph,
        total: matched_total,
        offset: input.offset,
        limit: input.limit,
        chunk_count: matched_chunks.len(),
        prototype_counts,
        instances,
    })
}

// ---- pcg.clear ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ClearInput {
    /// PCG graph ID.
    graph: String,
}

#[derive(Serialize, JsonSchema)]
struct ClearOutput {
    graph: String,
    cleared_chunks: usize,
    cleared_instances: u64,
}

fn clear_op(cx: &mut EditContext, input: ClearInput) -> Result<ClearOutput> {
    check_id("/graph", &input.graph)?;
    let graph = cx
        .scene_mut()
        .pcg_graphs
        .get_mut(&input.graph)
        .ok_or_else(|| {
            Error::new(
                Code::PcgNotFound,
                "/graph",
                format!("PCG graph {:?} does not exist", input.graph),
            )
        })?;
    let (cleared_chunks, cleared_instances) = match graph.generated.take() {
        Some(g) => (g.chunks.len(), g.total_instances),
        None => (0, 0),
    };
    Ok(ClearOutput {
        graph: input.graph,
        cleared_chunks,
        cleared_instances,
    })
}
