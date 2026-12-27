//! World partitioning, content fingerprinting, HLOD orchestration, deterministic streaming
//! traversal with safe-Rust `TrackedBytes` RAII memory accounting, and cell queries.
//! See `docs/world-streaming.md`.
pub mod evaluator;
pub mod hlod;
pub mod large_coords;
pub mod memory;
pub mod operations;

pub use large_coords::{
    LocateOutput, PrecisionCheckOutput, PrecisionIssue, locate_position, precision_check,
};

use crate::grid::read_tile_required;
use crate::pcg::storage::decode_chunk;
use formora_core::error::{Code, Error};
use formora_core::mesh::MeshAsset;
use formora_core::operation::Result;
use formora_core::project::AssetId;
use formora_core::scene::{EntityKind, Geometry, Scene};
use formora_core::terrain::{TerrainData, tile_key};
use formora_core::transforms::world_matrices_validated;
use formora_core::world_partition::{
    CUBE_DECODED_BYTES, DEFAULT_MAX_LOAD_BYTES_PER_TICK, DEFAULT_TICK_RATE,
    DEFAULT_UNLOAD_RADIUS_FACTOR, HlodManifest, HlodProxyEntry, HlodSummaryDoc, MAX_BUDGET_BYTES,
    MAX_BUDGET_MIB, MAX_FLIGHT_WAYPOINTS, MAX_HLOD_LEVELS, MAX_TICK_RATE, MAX_WORLD_CELLS,
    NEAR_CAMERA_PRECISION_RADIUS_M, PCG_DECODED_BYTES_PER_INSTANCE, PEAK_HEAP_ALLOWANCE_BYTES,
    PLANE_DECODED_BYTES, TERRAIN_DECODED_BYTES_PER_QUAD, TERRAIN_DECODED_BYTES_PER_SAMPLE,
    WorldCellRecord, WorldPartitionDoc, camera_relative_f32, cell_center, cell_distance, cell_key,
    check_world_bounds, decoded_hlod_bytes, decoded_mesh_bytes, hlod_proxy_key, to_cell_local_f32,
    world_to_cell,
};
use glam::{DMat4, DVec3};
use hlod::{TriMesh, max_aabb_deviation, simplify_qem};
use memory::{HeapCounter, TrackedBytes, sample_os_rss_bytes};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Computes the canonical SHA-256 fingerprint of all partitioned world content in `scene`.
/// Excludes `revision`, `time_seconds`, `annotations`, `active_camera`, and `world_partition`.
pub fn compute_content_sha256(scene: &Scene) -> Result<String> {
    let mut mesh_hashes = BTreeMap::new();
    for (id, handle) in &scene.mesh_assets {
        mesh_hashes.insert(id.clone(), handle.id().to_string());
    }
    let mut image_hashes = BTreeMap::new();
    for (id, img) in &scene.images {
        image_hashes.insert(
            id.clone(),
            json!({
                "asset": img.asset.id().to_string(),
                "width": img.width,
                "height": img.height,
            }),
        );
    }
    let mut pcg_summary = BTreeMap::new();
    for (id, graph) in &scene.pcg_graphs {
        let generated = graph.generated.as_ref().map(|g| {
            let chunks: BTreeMap<String, String> = g
                .chunks
                .iter()
                .map(|(k, v)| (k.clone(), v.asset.clone()))
                .collect();
            json!({
                "source_kind": g.source_kind,
                "source_id": g.source_id,
                "seed": g.seed,
                "region": g.region,
                "chunk_size_m": g.chunk_size_m,
                "graph_hash": g.graph_hash,
                "exclusions_hash": g.exclusions_hash,
                "prototypes": g.prototypes,
                "total_instances": g.total_instances,
                "chunks": chunks,
            })
        });
        pcg_summary.insert(id.clone(), json!({ "generated": generated }));
    }

    let mut payload = json!({
        "terrains": scene.terrains,
        "pcg_graphs": pcg_summary,
        "entities": scene.entities,
        "mesh_assets": mesh_hashes,
        "materials": scene.materials,
        "images": image_hashes,
        "collections": scene.collections,
    });
    payload.sort_all_objects();
    let bytes = serde_json::to_vec(&payload).map_err(|e| {
        Error::new(
            Code::WorldInvalidParameter,
            "",
            format!("failed to serialize world fingerprint: {e}"),
        )
    })?;
    Ok(format!("{:x}", Sha256::digest(&bytes)))
}

/// Checks that `scene.world_partition` exists and returns it.
pub fn require_partition(scene: &Scene) -> Result<&WorldPartitionDoc> {
    scene.world_partition.as_ref().ok_or_else(|| {
        Error::new(
            Code::WorldNotPartitioned,
            "",
            "project has not been partitioned yet",
        )
        .hint("run world.partition first")
    })
}

/// Checks that `scene.world_partition` exists and matches the current scene content hash.
pub fn require_fresh_partition(scene: &Scene) -> Result<&WorldPartitionDoc> {
    let wp = require_partition(scene)?;
    let current = compute_content_sha256(scene)?;
    if wp.content_sha256 != current {
        return Err(Error::new(
            Code::WorldPartitionStale,
            "",
            format!(
                "world partition is stale (partitioned {}, current {current})",
                wp.content_sha256
            ),
        )
        .hint("re-run world.partition and world.hlod_build after modifying scene, terrain, or PCG data"));
    }
    Ok(wp)
}

/// Encodes canonical sorted JSON bytes.
pub fn canonical_json_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let mut doc = serde_json::to_value(value).map_err(|e| {
        Error::new(
            Code::WorldInvalidParameter,
            "",
            format!("failed to encode canonical JSON: {e}"),
        )
    })?;
    doc.sort_all_objects();
    let mut bytes = serde_json::to_vec_pretty(&doc).map_err(|e| {
        Error::new(
            Code::WorldInvalidParameter,
            "",
            format!("failed to serialize canonical JSON: {e}"),
        )
    })?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn load_cells_index(
    wp: &WorldPartitionDoc,
    read_asset: &impl Fn(&AssetId) -> Result<Arc<[u8]>>,
) -> Result<BTreeMap<String, WorldCellRecord>> {
    let id: AssetId = wp.cells_index_asset.parse()?;
    let bytes = read_asset(&id)?;
    serde_json::from_slice(&bytes).map_err(|e| {
        Error::new(
            Code::ProjectCorrupt,
            "/world_partition/cells_index_asset",
            format!("invalid world cell index JSON: {e}"),
        )
    })
}

fn load_hlod_manifest(
    wp: &WorldPartitionDoc,
    read_asset: &impl Fn(&AssetId) -> Result<Arc<[u8]>>,
) -> Result<Option<HlodManifest>> {
    let Some(summary) = &wp.hlod else {
        return Ok(None);
    };
    let id: AssetId = summary.manifest_asset.parse()?;
    let bytes = read_asset(&id)?;
    let manifest: HlodManifest = serde_json::from_slice(&bytes).map_err(|e| {
        Error::new(
            Code::ProjectCorrupt,
            "/world_partition/hlod/manifest_asset",
            format!("invalid HLOD manifest JSON: {e}"),
        )
    })?;
    Ok(Some(manifest))
}

fn mesh_stats(mesh: &MeshAsset) -> (u64, u64) {
    let verts = mesh.vertices.len() as u64;
    let mut tris = mesh.triangles.len() as u64;
    for poly in mesh.polygons.values() {
        tris = tris.saturating_add(poly.vertices.len().saturating_sub(2) as u64);
    }
    (verts, tris)
}

fn empty_cell(cx: i32, cy: i32) -> WorldCellRecord {
    WorldCellRecord {
        cx,
        cy,
        terrain_samples: 0,
        non_boundary_terrain_samples: 0,
        terrain_quads: 0,
        terrain_bytes: 0,
        instance_count: 0,
        instance_bytes: 0,
        prototype_counts: BTreeMap::new(),
        prototype_mesh_bytes: 0,
        entity_ids: Vec::new(),
        entity_bytes: 0,
        source_triangles: 0,
        full_bytes: 0,
        aabb: [
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ],
    }
}

fn expand_aabb_point(aabb: &mut [f64; 6], p: [f64; 3]) {
    if p[0] < aabb[0] {
        aabb[0] = p[0];
    }
    if p[0] > aabb[1] {
        aabb[1] = p[0];
    }
    if p[1] < aabb[2] {
        aabb[2] = p[1];
    }
    if p[1] > aabb[3] {
        aabb[3] = p[1];
    }
    if p[2] < aabb[4] {
        aabb[4] = p[2];
    }
    if p[2] > aabb[5] {
        aabb[5] = p[2];
    }
}

fn finalize_cell_aabb(cell: &mut WorldCellRecord, cell_m: f64) {
    if !cell.aabb[0].is_finite() {
        let x0 = (cell.cx as f64) * cell_m;
        let y0 = (cell.cy as f64) * cell_m;
        cell.aabb = [x0, x0 + cell_m, y0, y0 + cell_m, 0.0, 0.0];
    }
}

fn check_cell_limit(cells: &BTreeMap<(i32, i32), WorldCellRecord>) -> Result<()> {
    if (cells.len() as u64) > MAX_WORLD_CELLS {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/cell_m",
            format!(
                "partition produces more than {MAX_WORLD_CELLS} populated cells; increase cell_m"
            ),
        ));
    }
    Ok(())
}

/// Computes world AABB and decoded byte/triangle counts for one scene entity.
fn entity_bounds_and_cost(
    scene: &Scene,
    world: DMat4,
    content: &EntityKind,
    mesh_cache: &BTreeMap<String, (u64, u64)>,
) -> Result<([f64; 6], u64, u64)> {
    let mut aabb = [
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ];
    let (bytes, tris) = match content {
        EntityKind::Mesh { geometry, .. } => match geometry {
            Geometry::Asset { id } => {
                let mesh = scene.mesh(id)?;
                for pos in mesh.vertices.values() {
                    let wp = world.transform_point3(DVec3::from_array(*pos));
                    expand_aabb_point(&mut aabb, wp.to_array());
                }
                let (v, t) = mesh_cache
                    .get(id)
                    .copied()
                    .unwrap_or_else(|| mesh_stats(mesh));
                (decoded_mesh_bytes(v, t), t)
            }
            Geometry::Cube { .. } => {
                for c in geometry.corners() {
                    let wp = world.transform_point3(DVec3::from_array(c));
                    expand_aabb_point(&mut aabb, wp.to_array());
                }
                (CUBE_DECODED_BYTES, 12)
            }
            Geometry::Plane { .. } => {
                for c in geometry.corners() {
                    let wp = world.transform_point3(DVec3::from_array(c));
                    expand_aabb_point(&mut aabb, wp.to_array());
                }
                (PLANE_DECODED_BYTES, 2)
            }
        },
        _ => {
            let p = world.w_axis;
            expand_aabb_point(&mut aabb, [p.x, p.y, p.z]);
            (0, 0)
        }
    };
    if !aabb[0].is_finite() {
        let p = world.w_axis;
        aabb = [p.x, p.x, p.y, p.y, p.z, p.z];
    }
    Ok((aabb, bytes, tris))
}

/// Result returned by [`partition_world`].
pub struct PartitionOutcome {
    pub doc: WorldPartitionDoc,
    pub cells_index_bytes: Vec<u8>,
}

/// Partitions terrains, PCG instances, and scene entities streamingly one tile/chunk at a time.
pub fn partition_world(
    scene: &Scene,
    cell_m: f64,
    read_asset: &impl Fn(&AssetId) -> Result<Arc<[u8]>>,
) -> Result<PartitionOutcome> {
    partition_world_with_origin(scene, cell_m, None, read_asset)
}

/// Like [`partition_world`], optionally setting `origin_cell` from a world position `rebase_origin`.
pub fn partition_world_with_origin(
    scene: &Scene,
    cell_m: f64,
    rebase_origin: Option<[f64; 3]>,
    read_asset: &impl Fn(&AssetId) -> Result<Arc<[u8]>>,
) -> Result<PartitionOutcome> {
    if !cell_m.is_finite()
        || !(formora_core::world_partition::MIN_CELL_SIZE_M
            ..=formora_core::world_partition::MAX_CELL_SIZE_M)
            .contains(&cell_m)
    {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/cell_m",
            format!(
                "cell_m must be finite and between {} and {} (got {cell_m})",
                formora_core::world_partition::MIN_CELL_SIZE_M,
                formora_core::world_partition::MAX_CELL_SIZE_M
            ),
        ));
    }
    let origin_cell = match rebase_origin {
        Some(pos) => {
            check_world_bounds(pos, "/rebase_origin")?;
            let (ox, oy) = world_to_cell(pos[0], pos[1], cell_m);
            [ox, oy]
        }
        None => [0, 0],
    };

    let mut cells: BTreeMap<(i32, i32), WorldCellRecord> = BTreeMap::new();
    let mut total_terrain_samples = 0_u64;
    let mut total_non_boundary_terrain_samples = 0_u64;
    let mut total_instances = 0_u64;

    // 1. Partition terrains streamingly one tile at a time.
    for terrain in scene.terrains.values() {
        let [bx0, bx1, by0, by1] = terrain.bounds();
        check_world_bounds([bx0, by0, terrain.min_height_m], "/terrains")?;
        check_world_bounds([bx1, by1, terrain.max_height_m], "/terrains")?;
        let origin = terrain.origin();
        let spacing = terrain.spacing_m;
        let total = terrain.total_samples as usize;
        let ts = terrain.tile_samples as usize;
        let tq = terrain.tile_quads() as usize;
        let tps = terrain.tiles_per_side;
        let n_tile = terrain.samples_per_tile();

        // Precompute cell index per global axis in O(total).
        let cx_axis: Vec<i32> = (0..total)
            .map(|gx| libm::floor((origin[0] + (gx as f64) * spacing) / cell_m) as i32)
            .collect();
        let cy_axis: Vec<i32> = (0..total)
            .map(|gy| libm::floor((origin[1] + (gy as f64) * spacing) / cell_m) as i32)
            .collect();

        // Group contiguous runs along each axis for fast exact sample/quad counting.
        let mut x_runs: Vec<(i32, usize, usize)> = Vec::new(); // (cx, start, end_exclusive)
        let mut start = 0;
        while start < total {
            let cx = cx_axis[start];
            let mut end = start + 1;
            while end < total && cx_axis[end] == cx {
                end += 1;
            }
            x_runs.push((cx, start, end));
            start = end;
        }
        let mut y_runs: Vec<(i32, usize, usize)> = Vec::new();
        let mut start = 0;
        while start < total {
            let cy = cy_axis[start];
            let mut end = start + 1;
            while end < total && cy_axis[end] == cy {
                end += 1;
            }
            y_runs.push((cy, start, end));
            start = end;
        }

        if (x_runs.len() as u64).saturating_mul(y_runs.len() as u64) > MAX_WORLD_CELLS {
            return Err(Error::new(
                Code::WorldInvalidParameter,
                "/cell_m",
                format!(
                    "terrain partition produces {} cells, exceeding {MAX_WORLD_CELLS}",
                    (x_runs.len() as u64).saturating_mul(y_runs.len() as u64)
                ),
            ));
        }

        for &(cy, ys, ye) in &y_runs {
            let wy0 = origin[1] + (ys as f64) * spacing;
            let wy1 = origin[1] + ((ye - 1) as f64) * spacing;
            let nb_y = ye.min(total.saturating_sub(1)).saturating_sub(ys.max(1));
            let quads_y = ye.min(total.saturating_sub(1)).saturating_sub(ys);
            for &(cx, xs, xe) in &x_runs {
                let wx0 = origin[0] + (xs as f64) * spacing;
                let wx1 = origin[0] + ((xe - 1) as f64) * spacing;
                let nb_x = xe.min(total.saturating_sub(1)).saturating_sub(xs.max(1));
                let quads_x = xe.min(total.saturating_sub(1)).saturating_sub(xs);
                let sample_cnt = ((xe - xs) as u64).saturating_mul((ye - ys) as u64);
                let nb_cnt = (nb_x as u64).saturating_mul(nb_y as u64);
                let quad_cnt = (quads_x as u64).saturating_mul(quads_y as u64);

                let entry = cells.entry((cx, cy)).or_insert_with(|| empty_cell(cx, cy));
                entry.terrain_samples = entry.terrain_samples.saturating_add(sample_cnt);
                entry.non_boundary_terrain_samples =
                    entry.non_boundary_terrain_samples.saturating_add(nb_cnt);
                entry.terrain_quads = entry.terrain_quads.saturating_add(quad_cnt);
                entry.source_triangles = entry
                    .source_triangles
                    .saturating_add(quad_cnt.saturating_mul(2));
                // Only update X/Y bounds here; Z comes from streamed tile samples below.
                if wx0 < entry.aabb[0] {
                    entry.aabb[0] = wx0;
                }
                if wx1 > entry.aabb[1] {
                    entry.aabb[1] = wx1;
                }
                if wy0 < entry.aabb[2] {
                    entry.aabb[2] = wy0;
                }
                if wy1 > entry.aabb[3] {
                    entry.aabb[3] = wy1;
                }
                total_terrain_samples = total_terrain_samples.saturating_add(sample_cnt);
                total_non_boundary_terrain_samples =
                    total_non_boundary_terrain_samples.saturating_add(nb_cnt);
            }
        }
        check_cell_limit(&cells)?;

        // Stream composite terrain tiles one tile at a time to record exact Z bounds per cell.
        for ty in 0..tps {
            let gy0 = (ty as usize) * tq;
            for tx in 0..tps {
                let gx0 = (tx as usize) * tq;
                let key = tile_key(tx, ty);
                let tile = read_tile_required(&terrain.composite_tiles, &key, n_tile, read_asset)?;
                let mut local_z: BTreeMap<(i32, i32), (f64, f64)> = BTreeMap::new();
                for ly in 0..ts {
                    let cy = cy_axis[gy0 + ly];
                    let row = ly * ts;
                    for lx in 0..ts {
                        let cx = cx_axis[gx0 + lx];
                        let z = f64::from(tile[row + lx]);
                        let zb = local_z
                            .entry((cx, cy))
                            .or_insert((f64::INFINITY, f64::NEG_INFINITY));
                        if z < zb.0 {
                            zb.0 = z;
                        }
                        if z > zb.1 {
                            zb.1 = z;
                        }
                    }
                }
                drop(tile);
                for ((cx, cy), (zmin, zmax)) in local_z {
                    if let Some(entry) = cells.get_mut(&(cx, cy)) {
                        if zmin < entry.aabb[4] {
                            entry.aabb[4] = zmin;
                        }
                        if zmax > entry.aabb[5] {
                            entry.aabb[5] = zmax;
                        }
                    }
                }
            }
        }
    }

    // Cache decoded mesh stats once (never keeping all mesh assets in memory).
    let mut mesh_cache: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for id in scene.mesh_assets.keys() {
        let mesh = scene.mesh(id)?;
        mesh_cache.insert(id.clone(), mesh_stats(mesh));
    }

    // 2. Partition PCG instances streamingly one chunk asset at a time.
    for graph in scene.pcg_graphs.values() {
        let Some(gen_doc) = &graph.generated else {
            continue;
        };
        for (ck, cref) in &gen_doc.chunks {
            let id: AssetId = cref.asset.parse()?;
            let bytes = read_asset(&id)?;
            let (origin, _, records) = decode_chunk(&bytes, ck)?;
            drop(bytes);
            check_world_bounds(origin, "/pcg_graphs")?;
            for rec in &records {
                let wx = origin[0] + f64::from(rec.position[0]);
                let wy = origin[1] + f64::from(rec.position[1]);
                let wz = origin[2] + f64::from(rec.position[2]);
                let (cx, cy) = world_to_cell(wx, wy, cell_m);
                let entry = cells.entry((cx, cy)).or_insert_with(|| empty_cell(cx, cy));
                entry.instance_count = entry.instance_count.saturating_add(1);
                if let Some(proto_name) = gen_doc.prototypes.get(rec.prototype_index as usize) {
                    *entry
                        .prototype_counts
                        .entry(proto_name.clone())
                        .or_insert(0) += 1;
                }
                expand_aabb_point(&mut entry.aabb, [wx, wy, wz]);
                total_instances = total_instances.saturating_add(1);
            }
            drop(records);
            check_cell_limit(&cells)?;
        }
    }

    // 3. Partition scene entities by world AABB center (span > cell_m => always_resident).
    let world_mats = world_matrices_validated(scene).map_err(|e| {
        Error::new(
            Code::SceneInvalid,
            "",
            format!("failed to evaluate world transforms: {e}"),
        )
    })?;
    let mut always_resident_entities = Vec::new();
    let mut always_resident_bytes = 0_u64;
    let mut total_entities = 0_u64;

    for (eid, entity) in &scene.entities {
        let mat = world_mats.get(eid).copied().unwrap_or(DMat4::IDENTITY);
        check_world_bounds([mat.w_axis.x, mat.w_axis.y, mat.w_axis.z], "/entities")?;
        let (aabb, ebytes, etris) =
            entity_bounds_and_cost(scene, mat, &entity.content, &mesh_cache)?;
        let span_x = aabb[1] - aabb[0];
        let span_y = aabb[3] - aabb[2];
        if span_x > cell_m || span_y > cell_m {
            always_resident_entities.push(eid.clone());
            always_resident_bytes = always_resident_bytes.saturating_add(ebytes);
        } else {
            let center_x = 0.5 * (aabb[0] + aabb[1]);
            let center_y = 0.5 * (aabb[2] + aabb[3]);
            let (cx, cy) = world_to_cell(center_x, center_y, cell_m);
            let entry = cells.entry((cx, cy)).or_insert_with(|| empty_cell(cx, cy));
            entry.entity_ids.push(eid.clone());
            entry.entity_bytes = entry.entity_bytes.saturating_add(ebytes);
            entry.source_triangles = entry.source_triangles.saturating_add(etris);
            expand_aabb_point(&mut entry.aabb, [aabb[0], aabb[2], aabb[4]]);
            expand_aabb_point(&mut entry.aabb, [aabb[1], aabb[3], aabb[5]]);
            total_entities = total_entities.saturating_add(1);
        }
    }
    always_resident_entities.sort();
    check_cell_limit(&cells)?;

    // 4. Finalize decoded byte totals for every cell using documented formulas.
    let mut total_raw_bytes = always_resident_bytes;
    let mut index_map: BTreeMap<String, WorldCellRecord> = BTreeMap::new();
    for ((cx, cy), mut cell) in cells {
        cell.entity_ids.sort();
        // Reset sentinel infinity in Z if a terrain cell had no finite samples somehow.
        if !cell.aabb[4].is_finite() || !cell.aabb[5].is_finite() {
            cell.aabb[4] = 0.0;
            cell.aabb[5] = 0.0;
        }
        finalize_cell_aabb(&mut cell, cell_m);
        cell.terrain_bytes = cell
            .terrain_samples
            .saturating_mul(TERRAIN_DECODED_BYTES_PER_SAMPLE)
            .saturating_add(
                cell.terrain_quads
                    .saturating_mul(TERRAIN_DECODED_BYTES_PER_QUAD),
            );
        cell.instance_bytes = cell
            .instance_count
            .saturating_mul(PCG_DECODED_BYTES_PER_INSTANCE);
        let mut proto_bytes = 0_u64;
        for proto_id in cell.prototype_counts.keys() {
            if let Some(&(v, t)) = mesh_cache.get(proto_id) {
                proto_bytes = proto_bytes.saturating_add(decoded_mesh_bytes(v, t));
            }
        }
        cell.prototype_mesh_bytes = proto_bytes;
        cell.full_bytes = cell
            .terrain_bytes
            .saturating_add(cell.instance_bytes)
            .saturating_add(cell.prototype_mesh_bytes)
            .saturating_add(cell.entity_bytes);
        total_raw_bytes = total_raw_bytes.saturating_add(cell.full_bytes);
        index_map.insert(cell_key(cx, cy), cell);
    }

    let cells_index_bytes = canonical_json_bytes(&index_map)?;
    let cells_index_asset = AssetId::of(&cells_index_bytes).to_string();
    let content_sha256 = compute_content_sha256(scene)?;

    let preserved_hlod = scene.world_partition.as_ref().and_then(|prev| {
        if prev.cell_m == cell_m && prev.content_sha256 == content_sha256 {
            prev.hlod.clone()
        } else {
            None
        }
    });

    let doc = WorldPartitionDoc {
        cell_m,
        content_sha256,
        cell_count: index_map.len() as u64,
        total_terrain_samples,
        total_non_boundary_terrain_samples,
        total_instances,
        total_entities,
        total_raw_bytes,
        always_resident_bytes,
        always_resident_entities,
        cells_index_asset,
        origin_cell,
        hlod: preserved_hlod,
    };

    Ok(PartitionOutcome {
        doc,
        cells_index_bytes,
    })
}

/// Samples a terrain patch covering world rectangle `[x0, x1] × [y0, y1]` into a regular grid mesh
/// capped to `max_side × max_side` quads while streaming only touching terrain tiles.
fn build_terrain_proxy_grid(
    terrain: &TerrainData,
    x0: f64,
    x1: f64,
    y0: f64,
    y1: f64,
    side: usize,
    read_asset: &impl Fn(&AssetId) -> Result<Arc<[u8]>>,
) -> Result<TriMesh> {
    let [bx0, bx1, by0, by1] = terrain.bounds();
    let cx0 = x0.max(bx0);
    let cx1 = x1.min(bx1);
    let cy0 = y0.max(by0);
    let cy1 = y1.min(by1);
    if cx1 <= cx0 || cy1 <= cy0 {
        return Ok(TriMesh::default());
    }
    let origin = terrain.origin();
    let spacing = terrain.spacing_m;
    let tq = terrain.tile_quads() as usize;
    let ts = terrain.tile_samples as usize;
    let n_tile = terrain.samples_per_tile();
    let max_g = (terrain.total_samples - 1) as f64;
    let mut tile_cache: BTreeMap<(u32, u32), Vec<f32>> = BTreeMap::new();

    let side = side.max(2);
    let mut positions = Vec::with_capacity((side + 1) * (side + 1));
    for iy in 0..=side {
        let wy = cy0 + (cy1 - cy0) * ((iy as f64) / (side as f64));
        let gy_f = ((wy - origin[1]) / spacing).clamp(0.0, max_g);
        let ty = (libm::floor(gy_f / (tq as f64)) as u32).min(terrain.tiles_per_side - 1);
        let ly = gy_f - ((ty as usize) * tq) as f64;
        for ix in 0..=side {
            let wx = cx0 + (cx1 - cx0) * ((ix as f64) / (side as f64));
            let gx_f = ((wx - origin[0]) / spacing).clamp(0.0, max_g);
            let tx = (libm::floor(gx_f / (tq as f64)) as u32).min(terrain.tiles_per_side - 1);
            let lx = gx_f - ((tx as usize) * tq) as f64;
            if let std::collections::btree_map::Entry::Vacant(v) = tile_cache.entry((tx, ty)) {
                let key = tile_key(tx, ty);
                let tile = read_tile_required(&terrain.composite_tiles, &key, n_tile, read_asset)?;
                v.insert(tile);
            }
            let tile = &tile_cache[&(tx, ty)];
            let (h, _, _) = crate::grid::sample_bilinear_tile(tile, ts as u32, spacing, lx, ly);
            positions.push([wx, wy, h]);
        }
    }
    tile_cache.clear();

    let mut triangles = Vec::with_capacity(side * side * 2);
    let stride = side + 1;
    for iy in 0..side {
        for ix in 0..side {
            let i00 = (iy * stride + ix) as u32;
            let i10 = (iy * stride + ix + 1) as u32;
            let i01 = ((iy + 1) * stride + ix) as u32;
            let i11 = ((iy + 1) * stride + ix + 1) as u32;
            triangles.push([i00, i10, i11]);
            triangles.push([i00, i11, i01]);
        }
    }
    Ok(TriMesh {
        positions,
        triangles,
    })
}

/// Result returned by [`build_hlod`].
pub struct HlodBuildOutcome {
    pub summary: HlodSummaryDoc,
    pub manifest_bytes: Vec<u8>,
    pub proxy_assets: Vec<Vec<u8>>,
}

/// Builds multi-level QEM-simplified HLOD proxies streamingly one cell at a time.
pub fn build_hlod(
    scene: &Scene,
    levels: u32,
    triangle_ratio: f64,
    read_asset: &impl Fn(&AssetId) -> Result<Arc<[u8]>>,
) -> Result<HlodBuildOutcome> {
    if levels == 0 || levels > MAX_HLOD_LEVELS {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/levels",
            format!("levels must be between 1 and {MAX_HLOD_LEVELS} (got {levels})"),
        ));
    }
    if !triangle_ratio.is_finite()
        || !(formora_core::world_partition::MIN_HLOD_TRIANGLE_RATIO..=1.0).contains(&triangle_ratio)
    {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/triangle_ratio",
            format!(
                "triangle_ratio must be finite and between {} and 1.0 (got {triangle_ratio})",
                formora_core::world_partition::MIN_HLOD_TRIANGLE_RATIO
            ),
        ));
    }

    let wp = require_fresh_partition(scene)?;
    let cells = load_cells_index(wp, read_asset)?;
    let cell_m = wp.cell_m;
    let aabb_tol = 0.02 * cell_m;

    let mut proxies: BTreeMap<String, HlodProxyEntry> = BTreeMap::new();
    let mut proxy_assets: Vec<Vec<u8>> = Vec::new();
    let mut level_1_meshes: BTreeMap<(i32, i32), (TriMesh, [f64; 6], u64)> = BTreeMap::new();

    let mut level_1_source_triangles = 0_u64;
    let mut level_1_triangles = 0_u64;
    let mut max_aabb_deviation_m = 0.0_f64;
    let mut total_hlod_bytes = 0_u64;

    // Level 1: one simplified proxy per populated cell.
    for cell in cells.values() {
        let src_tris = cell.source_triangles;
        let target_tris = (libm::floor((src_tris as f64) * triangle_ratio) as usize).max(12);
        let budget_tris =
            (libm::floor((src_tris as f64) * triangle_ratio) as u64).saturating_add(100);
        let qem_cap = (target_tris.saturating_mul(2)).clamp(24, 512);
        let side = (libm::sqrt((qem_cap as f64) * 0.5) as usize).clamp(2, 16);

        let mut merged = TriMesh::default();
        if cell.terrain_samples > 0 {
            let x0 = (cell.cx as f64) * cell_m;
            let x1 = x0 + cell_m;
            let y0 = (cell.cy as f64) * cell_m;
            let y1 = y0 + cell_m;
            for terrain in scene.terrains.values() {
                let grid = build_terrain_proxy_grid(terrain, x0, x1, y0, y1, side, read_asset)?;
                merged.merge(&grid);
            }
        }
        // Always include an AABB box anchor if the mesh is empty or misses any extreme face.
        let needs_anchor = merged
            .aabb()
            .is_none_or(|b| max_aabb_deviation(cell.aabb, b) > 0.5 * aabb_tol);
        if needs_anchor {
            merged.push_box(cell.aabb);
        }

        let simplified = simplify_qem(
            &merged,
            target_tris.min(budget_tris as usize),
            cell.aabb,
            aabb_tol,
        );
        let hlod_aabb = simplified.aabb().unwrap_or(cell.aabb);
        let dev = max_aabb_deviation(cell.aabb, hlod_aabb);
        if dev > max_aabb_deviation_m {
            max_aabb_deviation_m = dev;
        }

        let encoded = hlod::encode_hlod_mesh(&simplified, hlod_aabb)?;
        let asset_hash = AssetId::of(&encoded).to_string();
        let vcount = simplified.positions.len() as u32;
        let tcount = simplified.triangles.len() as u32;
        let decoded_bytes = decoded_hlod_bytes(u64::from(vcount), u64::from(tcount));

        level_1_source_triangles = level_1_source_triangles.saturating_add(src_tris);
        level_1_triangles = level_1_triangles.saturating_add(u64::from(tcount));
        total_hlod_bytes = total_hlod_bytes.saturating_add(decoded_bytes);

        proxies.insert(
            hlod_proxy_key(1, cell.cx, cell.cy),
            HlodProxyEntry {
                level: 1,
                cx: cell.cx,
                cy: cell.cy,
                asset: asset_hash,
                vertex_count: vcount,
                triangle_count: tcount,
                source_triangles: src_tris,
                decoded_bytes,
                source_aabb: cell.aabb,
                hlod_aabb,
                max_aabb_deviation_m: dev,
            },
        );
        proxy_assets.push(encoded);
        if levels > 1 {
            level_1_meshes.insert((cell.cx, cell.cy), (simplified, cell.aabb, src_tris));
        }
    }

    // Levels 2..=levels: merge 2x2 groups of child proxies and simplify again.
    type CellMeshEntry = (TriMesh, [f64; 6], u64);
    let mut prev_level_meshes = level_1_meshes;
    for lvl in 2..=levels {
        let mut groups: BTreeMap<(i32, i32), Vec<CellMeshEntry>> = BTreeMap::new();
        for ((cx, cy), item) in prev_level_meshes {
            let parent = (cx.div_euclid(2), cy.div_euclid(2));
            groups.entry(parent).or_default().push(item);
        }
        let mut next_level_meshes = BTreeMap::new();
        for ((pcx, pcy), children) in groups {
            let mut merged = TriMesh::default();
            let mut parent_aabb = [
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
            ];
            let mut src_tris = 0_u64;
            for (cmesh, caabb, csrc) in children {
                src_tris = src_tris.saturating_add(csrc);
                expand_aabb_point(&mut parent_aabb, [caabb[0], caabb[2], caabb[4]]);
                expand_aabb_point(&mut parent_aabb, [caabb[1], caabb[3], caabb[5]]);
                merged.merge(&cmesh);
            }
            let target_tris =
                libm::floor((merged.triangles.len() as f64) * triangle_ratio) as usize;
            let simplified = simplify_qem(&merged, target_tris.max(12), parent_aabb, aabb_tol);
            let hlod_aabb = simplified.aabb().unwrap_or(parent_aabb);
            let dev = max_aabb_deviation(parent_aabb, hlod_aabb);
            let encoded = hlod::encode_hlod_mesh(&simplified, hlod_aabb)?;
            let asset_hash = AssetId::of(&encoded).to_string();
            let vcount = simplified.positions.len() as u32;
            let tcount = simplified.triangles.len() as u32;
            let decoded_bytes = decoded_hlod_bytes(u64::from(vcount), u64::from(tcount));
            total_hlod_bytes = total_hlod_bytes.saturating_add(decoded_bytes);
            proxies.insert(
                hlod_proxy_key(lvl, pcx, pcy),
                HlodProxyEntry {
                    level: lvl,
                    cx: pcx,
                    cy: pcy,
                    asset: asset_hash,
                    vertex_count: vcount,
                    triangle_count: tcount,
                    source_triangles: src_tris,
                    decoded_bytes,
                    source_aabb: parent_aabb,
                    hlod_aabb,
                    max_aabb_deviation_m: dev,
                },
            );
            proxy_assets.push(encoded);
            if lvl < levels {
                next_level_meshes.insert((pcx, pcy), (simplified, parent_aabb, src_tris));
            }
        }
        prev_level_meshes = next_level_meshes;
    }

    let manifest = HlodManifest {
        levels,
        triangle_ratio,
        cell_m,
        proxies,
    };
    let manifest_bytes = canonical_json_bytes(&manifest)?;
    let manifest_asset = AssetId::of(&manifest_bytes).to_string();

    let summary = HlodSummaryDoc {
        levels,
        triangle_ratio,
        level_1_cell_count: cells.len() as u64,
        level_1_source_triangles,
        level_1_triangles,
        max_aabb_deviation_m,
        hlod_asset_count: manifest.proxies.len() as u64,
        total_hlod_bytes,
        manifest_asset,
    };

    Ok(HlodBuildOutcome {
        summary,
        manifest_bytes,
        proxy_assets,
    })
}

/// Parsed flight path specification for `world.traverse`.
#[derive(Debug, Clone)]
pub struct FlightPath {
    pub waypoints: Vec<[f64; 3]>,
    pub tick_rate: Option<u32>,
    pub max_load_bytes_per_tick: Option<u64>,
}

fn parse_waypoint_value(v: &Value, idx: usize) -> Result<[f64; 3]> {
    let coords = if let Some(arr) = v.as_array() {
        if arr.len() != 3 {
            return Err(Error::new(
                Code::WorldInvalidParameter,
                format!("/path/{idx}"),
                "waypoint array must have exactly 3 numbers [x, y, z]",
            ));
        }
        [
            arr[0].as_f64().unwrap_or(f64::NAN),
            arr[1].as_f64().unwrap_or(f64::NAN),
            arr[2].as_f64().unwrap_or(f64::NAN),
        ]
    } else if let Some(obj) = v.as_object() {
        if let Some(pos) = obj.get("position") {
            return parse_waypoint_value(pos, idx);
        }
        [
            obj.get("x").and_then(Value::as_f64).unwrap_or(f64::NAN),
            obj.get("y").and_then(Value::as_f64).unwrap_or(f64::NAN),
            obj.get("z").and_then(Value::as_f64).unwrap_or(f64::NAN),
        ]
    } else {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            format!("/path/{idx}"),
            "waypoint must be [x, y, z] or an object with x/y/z or position",
        ));
    };
    if !coords.iter().all(|c| c.is_finite()) {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            format!("/path/{idx}"),
            "waypoint coordinates must be finite numbers",
        ));
    }
    Ok(coords)
}

/// Parses a flight path JSON document.
pub fn parse_flight_path(bytes: &[u8]) -> Result<FlightPath> {
    let val: Value = serde_json::from_slice(bytes).map_err(|e| {
        Error::new(
            Code::WorldInvalidParameter,
            "/path",
            format!("invalid flight path JSON: {e}"),
        )
    })?;
    let (wp_vals, tick_rate, max_load) = if let Some(arr) = val.as_array() {
        (arr.as_slice(), None, None)
    } else if let Some(obj) = val.as_object() {
        let wps = obj
            .get("waypoints")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                Error::new(
                    Code::WorldInvalidParameter,
                    "/path",
                    "flight path object must contain a waypoints array",
                )
            })?;
        let tr = match obj.get("tick_rate") {
            Some(v) => {
                let raw = v.as_u64().ok_or_else(|| {
                    Error::new(
                        Code::WorldInvalidParameter,
                        "/path/tick_rate",
                        "tick_rate must be a positive integer",
                    )
                })?;
                let parsed = u32::try_from(raw).map_err(|_| {
                    Error::new(
                        Code::WorldInvalidParameter,
                        "/path/tick_rate",
                        format!("tick_rate must be between 1 and {MAX_TICK_RATE} (got {raw})"),
                    )
                })?;
                Some(parsed)
            }
            None => None,
        };
        let ml = match obj.get("max_load_bytes_per_tick") {
            Some(v) => {
                let raw = v.as_u64().ok_or_else(|| {
                    Error::new(
                        Code::WorldInvalidParameter,
                        "/path/max_load_bytes_per_tick",
                        "max_load_bytes_per_tick must be a positive integer",
                    )
                })?;
                if raw == 0 {
                    return Err(Error::new(
                        Code::WorldInvalidParameter,
                        "/path/max_load_bytes_per_tick",
                        "max_load_bytes_per_tick must be >= 1",
                    ));
                }
                Some(raw)
            }
            None => None,
        };
        (wps.as_slice(), tr, ml)
    } else {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/path",
            "flight path JSON must be an array of waypoints or an object",
        ));
    };
    if wp_vals.is_empty() {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/path",
            "flight path must contain at least one waypoint",
        ));
    }
    if wp_vals.len() > MAX_FLIGHT_WAYPOINTS {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/path",
            format!(
                "flight path has {} waypoints, exceeding limit {MAX_FLIGHT_WAYPOINTS}",
                wp_vals.len()
            ),
        ));
    }
    let mut waypoints = Vec::with_capacity(wp_vals.len());
    for (i, w) in wp_vals.iter().enumerate() {
        waypoints.push(parse_waypoint_value(w, i)?);
    }
    Ok(FlightPath {
        waypoints,
        tick_rate,
        max_load_bytes_per_tick: max_load,
    })
}

/// Per-tick streaming residency record written to `report.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TickReport {
    pub tick: u64,
    pub position: [f64; 3],
    pub origin_cell: [i32; 2],
    pub rebased: bool,
    pub max_near_camera_error_m: f64,
    pub resident_bytes: u64,
    pub full_cell_count: u64,
    pub hlod_cell_count: u64,
    pub unloaded_cell_count: u64,
    pub missing_cells: u64,
    pub load_count: u64,
    pub unload_count: u64,
    pub downgrade_count: u64,
    pub loaded_bytes: u64,
    pub heap_live_bytes: u64,
}

/// Deterministic traversal report written to `--report <path>` (excludes OS RSS by default).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraverseReport {
    pub schema_version: u32,
    pub cell_m: f64,
    pub budget_bytes: u64,
    pub load_radius_m: f64,
    pub unload_radius_m: f64,
    pub max_load_bytes_per_tick: u64,
    pub tick_rate: u32,
    pub content_sha256: String,
    pub total_raw_bytes: u64,
    pub always_resident_bytes: u64,
    pub minimum_required_bytes: u64,
    pub tick_count: u64,
    pub total_distance_m: f64,
    pub origin_rebase_count: u64,
    pub final_origin_cell: [i32; 2],
    pub max_near_camera_error_m: f64,
    pub total_load_count: u64,
    pub loads_after_initial: u64,
    pub total_unload_count: u64,
    pub total_downgrade_count: u64,
    pub total_missing_cells: u64,
    pub peak_resident_bytes: u64,
    pub peak_heap_bytes: u64,
    pub peak_heap_limit_bytes: u64,
    pub ticks: Vec<TickReport>,
}

/// Parameters for [`simulate_traverse`].
pub struct TraverseParams<'a> {
    pub flight: &'a FlightPath,
    pub budget_mib: f64,
    pub load_radius_m: f64,
    pub unload_radius_m: Option<f64>,
    pub max_load_bytes_per_tick: Option<u64>,
    pub tick_rate: Option<u32>,
    pub include_os_rss: bool,
}

enum ResidentKind {
    Full,
    Hlod,
}

struct ResidentCell {
    kind: ResidentKind,
    logical_bytes: u64,
    _payload: TrackedBytes,
}

fn parse_budget_bytes(budget_mib: f64) -> Result<u64> {
    if !budget_mib.is_finite() || budget_mib <= 0.0 || budget_mib > MAX_BUDGET_MIB {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/budget_mib",
            format!("budget_mib must be finite, > 0, and <= {MAX_BUDGET_MIB} (got {budget_mib})"),
        ));
    }
    let budget_bytes = libm::floor(budget_mib * 1024.0 * 1024.0) as u64;
    if budget_bytes == 0 || budget_bytes > MAX_BUDGET_BYTES {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/budget_mib",
            format!("budget_mib must resolve to between 1 and {MAX_BUDGET_BYTES} bytes"),
        ));
    }
    Ok(budget_bytes)
}

fn alloc_tracked(bytes: u64, counter: &HeapCounter) -> Result<TrackedBytes> {
    if bytes > MAX_BUDGET_BYTES {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/budget_mib",
            format!("resident payload {bytes} bytes exceeds maximum {MAX_BUDGET_BYTES}"),
        ));
    }
    let len = usize::try_from(bytes).map_err(|_| {
        Error::new(
            Code::WorldInvalidParameter,
            "/budget_mib",
            format!("resident payload {bytes} bytes does not fit in platform address space"),
        )
    })?;
    Ok(TrackedBytes::allocate(len, counter))
}

/// Runs deterministic fixed-tick streaming along `params.flight` with real `TrackedBytes` RAII
/// heap accounting and strict eviction-before-load ordering.
pub fn simulate_traverse(
    scene: &Scene,
    params: TraverseParams<'_>,
    read_asset: &impl Fn(&AssetId) -> Result<Arc<[u8]>>,
) -> Result<(TraverseReport, Option<u64>)> {
    let budget_bytes = parse_budget_bytes(params.budget_mib)?;
    if !params.load_radius_m.is_finite() || params.load_radius_m <= 0.0 {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/load_radius_m",
            format!(
                "load_radius_m must be finite and positive (got {})",
                params.load_radius_m
            ),
        ));
    }
    let unload_radius_m = params
        .unload_radius_m
        .unwrap_or(params.load_radius_m * DEFAULT_UNLOAD_RADIUS_FACTOR);
    if !unload_radius_m.is_finite() || unload_radius_m < params.load_radius_m {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/unload_radius_m",
            format!(
                "unload_radius_m ({unload_radius_m}) must be finite and >= load_radius_m ({})",
                params.load_radius_m
            ),
        ));
    }
    let max_load_bytes_per_tick = params
        .max_load_bytes_per_tick
        .or(params.flight.max_load_bytes_per_tick)
        .unwrap_or(DEFAULT_MAX_LOAD_BYTES_PER_TICK);
    if max_load_bytes_per_tick == 0 {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/max_load_bytes_per_tick",
            "max_load_bytes_per_tick must be >= 1",
        ));
    }
    let tick_rate = params
        .tick_rate
        .or(params.flight.tick_rate)
        .unwrap_or(DEFAULT_TICK_RATE);
    if tick_rate == 0 || tick_rate > MAX_TICK_RATE {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/tick_rate",
            format!("tick_rate must be between 1 and {MAX_TICK_RATE} (got {tick_rate})"),
        ));
    }

    let wp = require_fresh_partition(scene)?;
    let cells_map = load_cells_index(wp, read_asset)?;
    let hlod_manifest = load_hlod_manifest(wp, read_asset)?;
    let cell_m = wp.cell_m;

    // Precompute cell list with level-1 HLOD sizes (or full_bytes if HLOD has not been built).
    struct CellMeta {
        key: (i32, i32),
        full_bytes: u64,
        hlod_bytes: Option<(u32, u64)>,
        aabb: [f64; 6],
    }
    let mut cell_metas: Vec<CellMeta> = Vec::with_capacity(cells_map.len());
    for cell in cells_map.values() {
        let hlod_bytes = hlod_manifest.as_ref().and_then(|m| {
            m.proxies
                .get(&hlod_proxy_key(1, cell.cx, cell.cy))
                .map(|p| (1_u32, p.decoded_bytes))
        });
        cell_metas.push(CellMeta {
            key: (cell.cx, cell.cy),
            full_bytes: cell.full_bytes,
            hlod_bytes,
            aabb: cell.aabb,
        });
    }
    cell_metas.sort_by_key(|m| m.key);

    // Pre-check minimum required bytes and ±1e8 m world bounds across all waypoints BEFORE allocation.
    let mut minimum_required_bytes = wp.always_resident_bytes;
    let mut total_distance_m = 0.0_f64;
    for (wi, &pos) in params.flight.waypoints.iter().enumerate() {
        check_world_bounds(pos, &format!("/path/{wi}"))?;
        if wi > 0 {
            let prev = params.flight.waypoints[wi - 1];
            total_distance_m += libm::sqrt(
                (pos[0] - prev[0]) * (pos[0] - prev[0])
                    + (pos[1] - prev[1]) * (pos[1] - prev[1])
                    + (pos[2] - prev[2]) * (pos[2] - prev[2]),
            );
        }
        let mut tick_min = wp.always_resident_bytes;
        for m in &cell_metas {
            let d = cell_distance(pos[0], pos[1], m.key.0, m.key.1, cell_m);
            if d <= params.load_radius_m {
                let min_c = m.hlod_bytes.map_or(m.full_bytes, |(_, b)| b);
                tick_min = tick_min.saturating_add(min_c);
            }
        }
        if tick_min > minimum_required_bytes {
            minimum_required_bytes = tick_min;
        }
    }

    if minimum_required_bytes > budget_bytes {
        let mut details = Map::new();
        details.insert(
            "minimum_required_bytes".into(),
            json!(minimum_required_bytes),
        );
        details.insert("budget_bytes".into(), json!(budget_bytes));
        details.insert(
            "always_resident_bytes".into(),
            json!(wp.always_resident_bytes),
        );
        return Err(Error::new(
            Code::WorldBudgetTooSmall,
            "/budget_mib",
            format!(
                "budget {budget_bytes} bytes is smaller than minimum required {minimum_required_bytes} bytes"
            ),
        )
        .hint(format!(
            "increase --budget-mib to at least {}",
            minimum_required_bytes.div_ceil(1024 * 1024)
        ))
        .details(details));
    }

    let counter = HeapCounter::new();
    let _always_buf = if wp.always_resident_bytes > 0 {
        Some(alloc_tracked(wp.always_resident_bytes, &counter)?)
    } else {
        None
    };

    let mut live: BTreeMap<(i32, i32), ResidentCell> = BTreeMap::new();
    let mut resident_bytes = wp.always_resident_bytes;
    let mut peak_resident_bytes = resident_bytes;
    let mut total_load_count = 0_u64;
    let mut loads_after_initial = 0_u64;
    let mut total_unload_count = 0_u64;
    let mut total_downgrade_count = 0_u64;
    let mut total_missing_cells = 0_u64;
    let mut origin_cell = wp.origin_cell;
    let mut origin_rebase_count = 0_u64;
    let mut max_near_camera_error_m = 0.0_f64;
    let mut ticks = Vec::with_capacity(params.flight.waypoints.len());
    let total_cells = cell_metas.len() as u64;

    // Helper lookup from key -> index in cell_metas.
    let meta_idx: BTreeMap<(i32, i32), usize> = cell_metas
        .iter()
        .enumerate()
        .map(|(i, m)| (m.key, i))
        .collect();

    for (tick_i, &cam) in params.flight.waypoints.iter().enumerate() {
        let tick = tick_i as u64;
        let (cam_cx, cam_cy) = world_to_cell(cam[0], cam[1], cell_m);
        let rebased = [cam_cx, cam_cy] != origin_cell;
        if rebased {
            origin_cell = [cam_cx, cam_cy];
            origin_rebase_count = origin_rebase_count.saturating_add(1);
        }
        let mut tick_max_err = 0.0_f64;
        for m in &cell_metas {
            let [x0, x1, y0, y1, z0, z1] = m.aabb;
            let sample_points = [
                [x0, y0, z0],
                [x1, y1, z1],
                [0.5 * (x0 + x1), 0.5 * (y0 + y1), 0.5 * (z0 + z1)],
            ];
            for pt in sample_points {
                let d_exact = [pt[0] - cam[0], pt[1] - cam[1], pt[2] - cam[2]];
                let dist = libm::sqrt(
                    d_exact[0] * d_exact[0] + d_exact[1] * d_exact[1] + d_exact[2] * d_exact[2],
                );
                if dist <= NEAR_CAMERA_PRECISION_RADIUS_M {
                    let (_, co, local_f32) = to_cell_local_f32(pt, cell_m);
                    let gpu_pos = camera_relative_f32(co, local_f32, cam);
                    let ex = f64::from(gpu_pos[0]) - d_exact[0];
                    let ey = f64::from(gpu_pos[1]) - d_exact[1];
                    let ez = f64::from(gpu_pos[2]) - d_exact[2];
                    let err = libm::sqrt(ex * ex + ey * ey + ez * ez);
                    if err > tick_max_err {
                        tick_max_err = err;
                    }
                }
            }
        }
        if tick_max_err > max_near_camera_error_m {
            max_near_camera_error_m = tick_max_err;
        }
        let mut load_count = 0_u64;
        let mut unload_count = 0_u64;
        let mut downgrade_count = 0_u64;
        let mut loaded_bytes = 0_u64;

        // 1. Evict all live cells strictly outside unload_radius_m (DROP buffers first!).
        let to_evict: Vec<(i32, i32)> = live
            .keys()
            .copied()
            .filter(|&(cx, cy)| cell_distance(cam[0], cam[1], cx, cy, cell_m) > unload_radius_m)
            .collect();
        for key in to_evict {
            if let Some(removed) = live.remove(&key) {
                resident_bytes = resident_bytes.saturating_sub(removed.logical_bytes);
                drop(removed);
                unload_count += 1;
            }
        }

        // 2. Collect cells within load_radius_m sorted deterministically by (distance, cx, cy).
        let mut in_load: Vec<(f64, usize)> = Vec::new();
        for (idx, m) in cell_metas.iter().enumerate() {
            let d = cell_distance(cam[0], cam[1], m.key.0, m.key.1, cell_m);
            if d <= params.load_radius_m {
                in_load.push((d, idx));
            }
        }
        in_load.sort_by(|a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| cell_metas[a.1].key.cmp(&cell_metas[b.1].key))
        });

        // 3. Ensure every cell in load_radius_m has at least HLOD (or Full if no HLOD exists)
        //    loaded first, dropping farthest hysteresis cells before allocating if needed.
        for &(_, idx) in &in_load {
            let m = &cell_metas[idx];
            if live.contains_key(&m.key) {
                continue;
            }
            let (kind, target_bytes) = match m.hlod_bytes {
                Some((_, b)) => (ResidentKind::Hlod, b),
                None => (ResidentKind::Full, m.full_bytes),
            };
            // Evict farthest hysteresis cells outside load_radius_m before allocating.
            while resident_bytes.saturating_add(target_bytes) > budget_bytes {
                let candidate = live
                    .keys()
                    .copied()
                    .map(|k| (cell_distance(cam[0], cam[1], k.0, k.1, cell_m), k))
                    .filter(|(d, _)| *d > params.load_radius_m)
                    .max_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                if let Some((_, ek)) = candidate {
                    if let Some(removed) = live.remove(&ek) {
                        resident_bytes = resident_bytes.saturating_sub(removed.logical_bytes);
                        drop(removed);
                        unload_count += 1;
                        continue;
                    }
                }
                // Otherwise downgrade farthest Full cell inside load_radius_m to HLOD.
                let dg_candidate = live
                    .iter()
                    .filter_map(|(&k, rc)| {
                        if matches!(rc.kind, ResidentKind::Full) {
                            let hm = cell_metas[meta_idx[&k]].hlod_bytes?;
                            if hm.1 < rc.logical_bytes {
                                return Some((
                                    cell_distance(cam[0], cam[1], k.0, k.1, cell_m),
                                    k,
                                    hm,
                                ));
                            }
                        }
                        None
                    })
                    .max_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                if let Some((_, dk, (_, hb))) = dg_candidate {
                    if let Some(removed) = live.remove(&dk) {
                        resident_bytes = resident_bytes.saturating_sub(removed.logical_bytes);
                        drop(removed);
                    }
                    let buf = alloc_tracked(hb, &counter)?;
                    live.insert(
                        dk,
                        ResidentCell {
                            kind: ResidentKind::Hlod,
                            logical_bytes: hb,
                            _payload: buf,
                        },
                    );
                    resident_bytes = resident_bytes.saturating_add(hb);
                    downgrade_count += 1;
                } else {
                    break;
                }
            }
            if resident_bytes.saturating_add(target_bytes) <= budget_bytes {
                let buf = alloc_tracked(target_bytes, &counter)?;
                live.insert(
                    m.key,
                    ResidentCell {
                        kind,
                        logical_bytes: target_bytes,
                        _payload: buf,
                    },
                );
                resident_bytes = resident_bytes.saturating_add(target_bytes);
                loaded_bytes = loaded_bytes.saturating_add(target_bytes);
                load_count += 1;
            }
        }

        // 4. Upgrade nearest cells in load_radius_m from HLOD -> Full within budget & per-tick cap.
        for &(dist, idx) in &in_load {
            let m = &cell_metas[idx];
            let Some(cur) = live.get(&m.key) else {
                continue;
            };
            if matches!(cur.kind, ResidentKind::Full) {
                continue;
            }
            let cur_bytes = cur.logical_bytes;
            let delta = m.full_bytes.saturating_sub(cur_bytes);
            if loaded_bytes.saturating_add(m.full_bytes) > max_load_bytes_per_tick && tick > 0 {
                continue;
            }
            // Free hysteresis cells or strictly farther Full cells before allocating Full payload.
            let mut can_fit = resident_bytes.saturating_add(delta) <= budget_bytes;
            if !can_fit {
                loop {
                    let candidate = live
                        .keys()
                        .copied()
                        .map(|k| (cell_distance(cam[0], cam[1], k.0, k.1, cell_m), k))
                        .filter(|(d, _)| *d > params.load_radius_m)
                        .max_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                    if let Some((_, ek)) = candidate {
                        if let Some(removed) = live.remove(&ek) {
                            resident_bytes = resident_bytes.saturating_sub(removed.logical_bytes);
                            drop(removed);
                            unload_count += 1;
                        }
                        if resident_bytes.saturating_add(delta) <= budget_bytes {
                            can_fit = true;
                            break;
                        }
                        continue;
                    }
                    let dg_candidate = live
                        .iter()
                        .filter_map(|(&k, rc)| {
                            if k == m.key || !matches!(rc.kind, ResidentKind::Full) {
                                return None;
                            }
                            let kd = cell_distance(cam[0], cam[1], k.0, k.1, cell_m);
                            if kd <= dist {
                                return None;
                            }
                            let hm = cell_metas[meta_idx[&k]].hlod_bytes?;
                            if hm.1 < rc.logical_bytes {
                                Some((kd, k, hm))
                            } else {
                                None
                            }
                        })
                        .max_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                    if let Some((_, dk, (_, hb))) = dg_candidate {
                        if let Some(removed) = live.remove(&dk) {
                            resident_bytes = resident_bytes.saturating_sub(removed.logical_bytes);
                            drop(removed);
                        }
                        let buf = alloc_tracked(hb, &counter)?;
                        live.insert(
                            dk,
                            ResidentCell {
                                kind: ResidentKind::Hlod,
                                logical_bytes: hb,
                                _payload: buf,
                            },
                        );
                        resident_bytes = resident_bytes.saturating_add(hb);
                        downgrade_count += 1;
                        if resident_bytes.saturating_add(delta) <= budget_bytes {
                            can_fit = true;
                            break;
                        }
                    } else {
                        break;
                    }
                }
            }
            if can_fit {
                // Drop old HLOD buffer BEFORE allocating the Full buffer!
                if let Some(old) = live.remove(&m.key) {
                    resident_bytes = resident_bytes.saturating_sub(old.logical_bytes);
                    drop(old);
                }
                let buf = alloc_tracked(m.full_bytes, &counter)?;
                live.insert(
                    m.key,
                    ResidentCell {
                        kind: ResidentKind::Full,
                        logical_bytes: m.full_bytes,
                        _payload: buf,
                    },
                );
                resident_bytes = resident_bytes.saturating_add(m.full_bytes);
                loaded_bytes = loaded_bytes.saturating_add(m.full_bytes);
                load_count += 1;
            }
        }

        // 5. Tally tick residency & coverage invariants.
        let mut full_cell_count = 0_u64;
        let mut hlod_cell_count = 0_u64;
        for rc in live.values() {
            match rc.kind {
                ResidentKind::Full => full_cell_count += 1,
                ResidentKind::Hlod => hlod_cell_count += 1,
            }
        }
        let missing_cells = in_load
            .iter()
            .filter(|&&(_, idx)| !live.contains_key(&cell_metas[idx].key))
            .count() as u64;
        let unloaded_cell_count = total_cells.saturating_sub(full_cell_count + hlod_cell_count);

        if resident_bytes > peak_resident_bytes {
            peak_resident_bytes = resident_bytes;
        }
        total_load_count = total_load_count.saturating_add(load_count);
        if tick > 0 {
            loads_after_initial = loads_after_initial.saturating_add(load_count);
        }
        total_unload_count = total_unload_count.saturating_add(unload_count);
        total_downgrade_count = total_downgrade_count.saturating_add(downgrade_count);
        total_missing_cells = total_missing_cells.saturating_add(missing_cells);

        ticks.push(TickReport {
            tick,
            position: cam,
            origin_cell,
            rebased,
            max_near_camera_error_m: tick_max_err,
            resident_bytes,
            full_cell_count,
            hlod_cell_count,
            unloaded_cell_count,
            missing_cells,
            load_count,
            unload_count,
            downgrade_count,
            loaded_bytes,
            heap_live_bytes: counter.live_bytes(),
        });
    }

    let peak_heap_bytes = counter.peak_bytes();
    let peak_heap_limit_bytes =
        (budget_bytes.saturating_mul(5) / 4).saturating_add(PEAK_HEAP_ALLOWANCE_BYTES);
    let os_rss = if params.include_os_rss {
        sample_os_rss_bytes()
    } else {
        None
    };

    let report = TraverseReport {
        schema_version: 1,
        cell_m,
        budget_bytes,
        load_radius_m: params.load_radius_m,
        unload_radius_m,
        max_load_bytes_per_tick,
        tick_rate,
        content_sha256: wp.content_sha256.clone(),
        total_raw_bytes: wp.total_raw_bytes,
        always_resident_bytes: wp.always_resident_bytes,
        minimum_required_bytes,
        tick_count: ticks.len() as u64,
        total_distance_m,
        origin_rebase_count,
        final_origin_cell: origin_cell,
        max_near_camera_error_m,
        total_load_count,
        loads_after_initial,
        total_unload_count,
        total_downgrade_count,
        total_missing_cells,
        peak_resident_bytes,
        peak_heap_bytes,
        peak_heap_limit_bytes,
        ticks,
    };
    Ok((report, os_rss))
}

/// One cell entry returned by `world.cells`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct CellQueryInfo {
    pub cx: i32,
    pub cy: i32,
    pub key: String,
    pub center: [f64; 2],
    pub distance_m: f64,
    pub state: String,
    pub hlod_level: Option<u32>,
    pub full_bytes: u64,
    pub hlod_bytes: Option<u64>,
    pub terrain_samples: u64,
    pub instance_count: u64,
    pub entity_ids: Vec<String>,
    pub aabb: [f64; 6],
}

/// Result returned by `world.cells`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct CellsQueryOutput {
    pub at: [f64; 3],
    pub radius_m: f64,
    pub cell_m: f64,
    pub stale: bool,
    pub always_resident_bytes: u64,
    pub always_resident_entities: Vec<String>,
    pub cell_count: usize,
    pub cells: Vec<CellQueryInfo>,
}

/// Queries partitioned cells within `radius_m` of `at`, sorted by `(distance_m, cx, cy)`.
pub fn query_cells(
    scene: &Scene,
    at: [f64; 3],
    radius_m: f64,
    budget_mib: Option<f64>,
    load_radius_m: Option<f64>,
    read_asset: &impl Fn(&AssetId) -> Result<Arc<[u8]>>,
) -> Result<CellsQueryOutput> {
    check_world_bounds(at, "/at")?;
    if !radius_m.is_finite() || radius_m < 0.0 {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/radius_m",
            "radius_m must be finite and non-negative",
        ));
    }
    let wp = require_partition(scene)?;
    let stale = compute_content_sha256(scene)? != wp.content_sha256;
    let cells_map = load_cells_index(wp, read_asset)?;
    let hlod_manifest = load_hlod_manifest(wp, read_asset)?;
    let load_r = load_radius_m.unwrap_or(radius_m);
    if !load_r.is_finite() || load_r < 0.0 {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/load_radius_m",
            format!("load_radius_m must be finite and non-negative (got {load_r})"),
        ));
    }
    let budget_bytes = match budget_mib {
        Some(mib) => parse_budget_bytes(mib)?,
        None => u64::MAX,
    };

    let mut matched: Vec<CellQueryInfo> = Vec::new();
    for (key, cell) in &cells_map {
        let dist = cell_distance(at[0], at[1], cell.cx, cell.cy, wp.cell_m);
        if dist > radius_m {
            continue;
        }
        let hlod_bytes = hlod_manifest
            .as_ref()
            .and_then(|m| m.proxies.get(&hlod_proxy_key(1, cell.cx, cell.cy)))
            .map(|p| p.decoded_bytes);
        matched.push(CellQueryInfo {
            cx: cell.cx,
            cy: cell.cy,
            key: key.clone(),
            center: cell_center(cell.cx, cell.cy, wp.cell_m),
            distance_m: dist,
            state: "unloaded".into(),
            hlod_level: None,
            full_bytes: cell.full_bytes,
            hlod_bytes,
            terrain_samples: cell.terrain_samples,
            instance_count: cell.instance_count,
            entity_ids: cell.entity_ids.clone(),
            aabb: cell.aabb,
        });
    }
    matched.sort_by(|a, b| {
        a.distance_m
            .total_cmp(&b.distance_m)
            .then_with(|| (a.cx, a.cy).cmp(&(b.cx, b.cy)))
    });

    let mut used = wp.always_resident_bytes;
    for item in &mut matched {
        if item.distance_m > load_r {
            continue;
        }
        if used.saturating_add(item.full_bytes) <= budget_bytes {
            used = used.saturating_add(item.full_bytes);
            item.state = "full".into();
        } else if let Some(hb) = item.hlod_bytes {
            if used.saturating_add(hb) <= budget_bytes {
                used = used.saturating_add(hb);
                item.state = "hlod".into();
                item.hlod_level = Some(1);
            }
        }
    }

    Ok(CellsQueryOutput {
        at,
        radius_m,
        cell_m: wp.cell_m,
        stale,
        always_resident_bytes: wp.always_resident_bytes,
        always_resident_entities: wp.always_resident_entities.clone(),
        cell_count: matched.len(),
        cells: matched,
    })
}
