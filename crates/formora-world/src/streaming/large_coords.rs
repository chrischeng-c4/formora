//! Large-world coordinate location and precision auditing (`world.locate`, `world.precision_check`).
//! See `docs/large-world-coordinates.md`.
use crate::pcg::storage::decode_chunk;
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use formora_core::project::AssetId;
use formora_core::scene::Scene;
use formora_core::transforms::world_matrices_validated;
use formora_core::world_partition::{
    DEFAULT_CELL_SIZE_M, MAX_LOCAL_EXTENT_M, MAX_WORLD_COORD_M, check_world_bounds, f32_ulp,
    is_in_world_bounds, to_cell_local_f32,
};
use glam::DVec3;
use schemars::JsonSchema;
use serde::Serialize;
use std::sync::Arc;

/// Result returned by `world.locate`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct LocateOutput {
    /// Original query position in `f64` meters.
    pub position: [f64; 3],
    /// Grid cell edge length in meters (`scene.world_partition.cell_m` or default `256.0`).
    pub cell_m: f64,
    /// 3D half-open cell indices `[cx, cy, cz]`.
    pub cell: [i32; 3],
    /// 2D XY cell indices `[cx, cy]`.
    pub cell_2d: [i32; 2],
    /// Exact `f64` world origin `[cx * cell_m, cy * cell_m, cz * cell_m]` of `cell`.
    pub cell_origin_m: [f64; 3],
    /// Exact `f64` offset from `cell_origin_m` (strictly in `[0, cell_m)`).
    pub local_offset_m: [f64; 3],
    /// Cell-relative offset quantized to `f32`.
    pub local_offset_f32: [f32; 3],
    /// World position reconstructed as `cell_origin_m + local_offset_m`.
    pub reconstructed_world_m: [f64; 3],
    /// Single-precision (`f32`) ULP spacing in meters at the world coordinate magnitude.
    pub f32_ulp_at_world_m: [f64; 3],
    /// Single-precision (`f32`) ULP spacing in meters at the cell-local offset magnitude.
    pub f32_ulp_in_cell_m: [f64; 3],
    /// Worst-case cell-relative `f32` quantization error (`0.5 * max_axis(f32_ulp_in_cell_m)`).
    pub max_f32_error_m: f64,
}

/// Computes cell coordinates, `f64` cell origin, cell-local `f32` offset, and ULP metrics
/// for a world position in `±MAX_WORLD_COORD_M`. Independent of streaming `origin_cell`.
pub fn locate_position(scene: &Scene, position: [f64; 3]) -> Result<LocateOutput> {
    check_world_bounds(position, "/position")?;
    let cell_m = scene
        .world_partition
        .as_ref()
        .map_or(DEFAULT_CELL_SIZE_M, |wp| wp.cell_m);
    let (cell, cell_origin_m, local_offset_f32) = to_cell_local_f32(position, cell_m);
    let local_offset_m = [
        position[0] - cell_origin_m[0],
        position[1] - cell_origin_m[1],
        position[2] - cell_origin_m[2],
    ];
    let reconstructed_world_m = [
        cell_origin_m[0] + local_offset_m[0],
        cell_origin_m[1] + local_offset_m[1],
        cell_origin_m[2] + local_offset_m[2],
    ];
    let f32_ulp_at_world_m = [
        f32_ulp(position[0]),
        f32_ulp(position[1]),
        f32_ulp(position[2]),
    ];
    let f32_ulp_in_cell_m = [
        f32_ulp(local_offset_m[0]),
        f32_ulp(local_offset_m[1]),
        f32_ulp(local_offset_m[2]),
    ];
    let max_f32_error_m = 0.5
        * f32_ulp_in_cell_m[0]
            .max(f32_ulp_in_cell_m[1])
            .max(f32_ulp_in_cell_m[2]);

    Ok(LocateOutput {
        position,
        cell_m,
        cell,
        cell_2d: [cell[0], cell[1]],
        cell_origin_m,
        local_offset_m,
        local_offset_f32,
        reconstructed_world_m,
        f32_ulp_at_world_m,
        f32_ulp_in_cell_m,
        max_f32_error_m,
    })
}

/// One precision or bounds finding reported by `world.precision_check`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct PrecisionIssue {
    /// Stable issue code (`"world.local_extent"` or `"world.out_of_bounds"`).
    pub code: String,
    /// Element kind (`"entity"`, `"mesh"`, `"terrain"`, `"pcg_chunk"`, or `"world_partition"`).
    pub kind: String,
    /// Element identifier.
    pub id: String,
    /// Human-readable description.
    pub message: String,
    /// Maximum coordinate magnitude observed in meters (when finite).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_coord_m: Option<f64>,
    /// Maximum single-axis span observed in meters (for mesh assets).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span_m: Option<f64>,
    /// Threshold limit in meters that was exceeded.
    pub limit_m: f64,
    /// Estimated worst-case `f32` quantization error in meters (or `f64::MAX` / non-finite fallback).
    pub error_m: f64,
}

/// Result returned by `world.precision_check`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct PrecisionCheckOutput {
    pub passed: bool,
    pub cell_m: f64,
    pub max_error_m: f64,
    pub max_world_coord_m: f64,
    pub max_local_extent_m: f64,
    pub checked_entities: usize,
    pub checked_meshes: usize,
    pub checked_terrains: usize,
    pub checked_pcg_chunks: usize,
    pub worst_cell_error_m: f64,
    pub issue_count: usize,
    pub issues: Vec<PrecisionIssue>,
}

fn max_abs_axis(v: [f64; 3]) -> f64 {
    v[0].abs().max(v[1].abs()).max(v[2].abs())
}

fn finite_or_none(v: f64) -> Option<f64> {
    v.is_finite().then_some(v)
}

/// Audits entities, mesh assets, terrains, and PCG chunks for `world.out_of_bounds`,
/// `world.local_extent` (`|v| > 8192 m` or span `> 8192 m`), and cell-relative `f32`
/// quantization error exceeding `max_error_m`.
pub fn precision_check(
    scene: &Scene,
    max_error_m: f64,
    read_asset: &impl Fn(&AssetId) -> Result<Arc<[u8]>>,
) -> Result<PrecisionCheckOutput> {
    if !max_error_m.is_finite() || max_error_m <= 0.0 {
        return Err(Error::new(
            Code::WorldInvalidParameter,
            "/max_error_m",
            format!("max_error_m must be finite and > 0 (got {max_error_m})"),
        ));
    }

    let cell_m = scene
        .world_partition
        .as_ref()
        .map_or(DEFAULT_CELL_SIZE_M, |wp| wp.cell_m);
    let mut issues: Vec<PrecisionIssue> = Vec::new();
    let mut worst_cell_error_m = 0.0_f64;

    if let Some(wp) = &scene.world_partition {
        let ox = f64::from(wp.origin_cell[0]) * wp.cell_m;
        let oy = f64::from(wp.origin_cell[1]) * wp.cell_m;
        if !is_in_world_bounds([ox, oy, 0.0]) {
            let max_c = ox.abs().max(oy.abs());
            issues.push(PrecisionIssue {
                code: Code::WorldOutOfBounds.as_str().into(),
                kind: "world_partition".into(),
                id: "origin_cell".into(),
                message: format!(
                    "world_partition.origin_cell {:?} maps outside ±{MAX_WORLD_COORD_M:.0} m",
                    wp.origin_cell
                ),
                max_coord_m: finite_or_none(max_c),
                span_m: None,
                limit_m: MAX_WORLD_COORD_M,
                error_m: 0.5 * f32_ulp(max_c),
            });
        }
    }

    // 1. Check mesh assets for local coordinate extent (> 8192 m) and f32 error.
    let mut checked_meshes = 0usize;
    for id in scene.mesh_assets.keys() {
        checked_meshes += 1;
        let mesh = scene.mesh(id)?;
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        let mut max_abs = 0.0_f64;
        let mut non_finite = false;
        for pos in mesh.vertices.values() {
            if !pos.iter().all(|c| c.is_finite()) {
                non_finite = true;
                break;
            }
            for i in 0..3 {
                lo[i] = lo[i].min(pos[i]);
                hi[i] = hi[i].max(pos[i]);
                max_abs = max_abs.max(pos[i].abs());
            }
        }
        if non_finite {
            issues.push(PrecisionIssue {
                code: Code::WorldOutOfBounds.as_str().into(),
                kind: "mesh".into(),
                id: id.clone(),
                message: format!("mesh {id:?} contains non-finite vertex coordinates"),
                max_coord_m: None,
                span_m: None,
                limit_m: MAX_WORLD_COORD_M,
                error_m: 0.0,
            });
            continue;
        }
        let span = if mesh.vertices.is_empty() {
            0.0
        } else {
            (hi[0] - lo[0]).max(hi[1] - lo[1]).max(hi[2] - lo[2])
        };
        let err = 0.5 * f32_ulp(max_abs);
        if max_abs > MAX_LOCAL_EXTENT_M || span > MAX_LOCAL_EXTENT_M {
            issues.push(PrecisionIssue {
                code: Code::WorldLocalExtent.as_str().into(),
                kind: "mesh".into(),
                id: id.clone(),
                message: format!(
                    "mesh {id:?} local extent (max |v|={max_abs:.3} m, span={span:.3} m) exceeds {MAX_LOCAL_EXTENT_M:.0} m"
                ),
                max_coord_m: finite_or_none(max_abs),
                span_m: finite_or_none(span),
                limit_m: MAX_LOCAL_EXTENT_M,
                error_m: err,
            });
        } else if err > max_error_m {
            issues.push(PrecisionIssue {
                code: Code::WorldLocalExtent.as_str().into(),
                kind: "mesh".into(),
                id: id.clone(),
                message: format!(
                    "mesh {id:?} local f32 quantization error {err:.6} m exceeds max_error_m {max_error_m:.6} m"
                ),
                max_coord_m: finite_or_none(max_abs),
                span_m: finite_or_none(span),
                limit_m: max_error_m,
                error_m: err,
            });
        }
    }

    // 2. Check entities (world bounds + cell-relative f32 error + transformed mesh bounds).
    let mut checked_entities = 0usize;
    match world_matrices_validated(scene) {
        Ok(world_mats) => {
            for (id, entity) in &scene.entities {
                checked_entities += 1;
                let Some(mat) = world_mats.get(id) else {
                    continue;
                };
                let w = mat.w_axis;
                let pos = [w.x, w.y, w.z];
                if !is_in_world_bounds(pos) {
                    let max_c = max_abs_axis(pos);
                    issues.push(PrecisionIssue {
                        code: Code::WorldOutOfBounds.as_str().into(),
                        kind: "entity".into(),
                        id: id.clone(),
                        message: format!(
                            "entity {id:?} world position [{:.3e}, {:.3e}, {:.3e}] exceeds ±{MAX_WORLD_COORD_M:.0} m",
                            pos[0], pos[1], pos[2]
                        ),
                        max_coord_m: finite_or_none(max_c),
                        span_m: None,
                        limit_m: MAX_WORLD_COORD_M,
                        error_m: if max_c.is_finite() { 0.5 * f32_ulp(max_c) } else { 0.0 },
                    });
                    continue;
                }
                let (_, origin, _) = to_cell_local_f32(pos, cell_m);
                let local_max =
                    max_abs_axis([pos[0] - origin[0], pos[1] - origin[1], pos[2] - origin[2]]);
                let cell_err = 0.5 * f32_ulp(local_max);
                if cell_err > worst_cell_error_m {
                    worst_cell_error_m = cell_err;
                }
                if cell_err > max_error_m {
                    issues.push(PrecisionIssue {
                        code: Code::WorldLocalExtent.as_str().into(),
                        kind: "entity".into(),
                        id: id.clone(),
                        message: format!(
                            "entity {id:?} cell-relative f32 error {cell_err:.6} m exceeds max_error_m {max_error_m:.6} m"
                        ),
                        max_coord_m: finite_or_none(local_max),
                        span_m: None,
                        limit_m: max_error_m,
                        error_m: cell_err,
                    });
                }
                if let formora_core::scene::EntityKind::Mesh {
                    geometry: formora_core::scene::Geometry::Asset { id: mesh_id },
                    ..
                } = &entity.content
                {
                    if let Ok(mesh) = scene.mesh(mesh_id) {
                        let mut worst_v = 0.0_f64;
                        let mut oob = false;
                        for v in mesh.vertices.values() {
                            let wp = mat.transform_point3(DVec3::from_array(*v));
                            let arr = wp.to_array();
                            if !is_in_world_bounds(arr) {
                                oob = true;
                                worst_v = worst_v.max(max_abs_axis(arr));
                                break;
                            }
                        }
                        if oob {
                            issues.push(PrecisionIssue {
                                code: Code::WorldOutOfBounds.as_str().into(),
                                kind: "entity".into(),
                                id: id.clone(),
                                message: format!(
                                    "entity {id:?} has transformed mesh vertices outside ±{MAX_WORLD_COORD_M:.0} m"
                                ),
                                max_coord_m: finite_or_none(worst_v),
                                span_m: None,
                                limit_m: MAX_WORLD_COORD_M,
                                error_m: if worst_v.is_finite() { 0.5 * f32_ulp(worst_v) } else { 0.0 },
                            });
                        }
                    }
                }
            }
        }
        Err(err) => {
            issues.push(PrecisionIssue {
                code: Code::WorldOutOfBounds.as_str().into(),
                kind: "scene".into(),
                id: "transforms".into(),
                message: format!("failed to evaluate entity world transforms: {err}"),
                max_coord_m: None,
                span_m: None,
                limit_m: MAX_WORLD_COORD_M,
                error_m: 0.0,
            });
        }
    }

    // 3. Check terrains against world bounds and cell-relative error.
    let mut checked_terrains = 0usize;
    let terrain_cell_err = 0.5 * f32_ulp(cell_m);
    for (id, terrain) in &scene.terrains {
        checked_terrains += 1;
        let [bx0, bx1, by0, by1] = terrain.bounds();
        let corners = [
            [bx0, by0, terrain.min_height_m],
            [bx1, by1, terrain.max_height_m],
        ];
        if !corners.iter().all(|&c| is_in_world_bounds(c)) {
            let max_c = bx0
                .abs()
                .max(bx1.abs())
                .max(by0.abs())
                .max(by1.abs())
                .max(terrain.min_height_m.abs())
                .max(terrain.max_height_m.abs());
            issues.push(PrecisionIssue {
                code: Code::WorldOutOfBounds.as_str().into(),
                kind: "terrain".into(),
                id: id.clone(),
                message: format!("terrain {id:?} bounds exceed ±{MAX_WORLD_COORD_M:.0} m"),
                max_coord_m: finite_or_none(max_c),
                span_m: None,
                limit_m: MAX_WORLD_COORD_M,
                error_m: if max_c.is_finite() {
                    0.5 * f32_ulp(max_c)
                } else {
                    0.0
                },
            });
        } else {
            if terrain_cell_err > worst_cell_error_m {
                worst_cell_error_m = terrain_cell_err;
            }
            if terrain_cell_err > max_error_m {
                issues.push(PrecisionIssue {
                    code: Code::WorldLocalExtent.as_str().into(),
                    kind: "terrain".into(),
                    id: id.clone(),
                    message: format!(
                        "terrain {id:?} cell-relative f32 error {terrain_cell_err:.6} m exceeds max_error_m {max_error_m:.6} m"
                    ),
                    max_coord_m: Some(cell_m),
                    span_m: None,
                    limit_m: max_error_m,
                    error_m: terrain_cell_err,
                });
            }
        }
    }

    // 4. Check PCG generated chunks against world bounds and local offset limits.
    let mut checked_pcg_chunks = 0usize;
    for (gid, graph) in &scene.pcg_graphs {
        let Some(gen_doc) = &graph.generated else {
            continue;
        };
        for (ck, cref) in &gen_doc.chunks {
            checked_pcg_chunks += 1;
            let asset_id: AssetId = cref.asset.parse()?;
            let bytes = read_asset(&asset_id)?;
            let (origin, _, records) = decode_chunk(&bytes, ck)?;
            let chunk_id = format!("{gid}/{ck}");
            if !is_in_world_bounds(origin) {
                let max_c = max_abs_axis(origin);
                issues.push(PrecisionIssue {
                    code: Code::WorldOutOfBounds.as_str().into(),
                    kind: "pcg_chunk".into(),
                    id: chunk_id,
                    message: format!(
                        "PCG chunk {gid}/{ck} origin exceeds ±{MAX_WORLD_COORD_M:.0} m"
                    ),
                    max_coord_m: finite_or_none(max_c),
                    span_m: None,
                    limit_m: MAX_WORLD_COORD_M,
                    error_m: if max_c.is_finite() {
                        0.5 * f32_ulp(max_c)
                    } else {
                        0.0
                    },
                });
                continue;
            }
            let mut max_local = 0.0_f64;
            for rec in &records {
                let lm = max_abs_axis([
                    f64::from(rec.position[0]),
                    f64::from(rec.position[1]),
                    f64::from(rec.position[2]),
                ]);
                if lm > max_local {
                    max_local = lm;
                }
            }
            let err = 0.5 * f32_ulp(max_local);
            if err > worst_cell_error_m {
                worst_cell_error_m = err;
            }
            if max_local > MAX_LOCAL_EXTENT_M {
                issues.push(PrecisionIssue {
                    code: Code::WorldLocalExtent.as_str().into(),
                    kind: "pcg_chunk".into(),
                    id: chunk_id,
                    message: format!(
                        "PCG chunk {gid}/{ck} local offset {max_local:.3} m exceeds {MAX_LOCAL_EXTENT_M:.0} m"
                    ),
                    max_coord_m: finite_or_none(max_local),
                    span_m: None,
                    limit_m: MAX_LOCAL_EXTENT_M,
                    error_m: err,
                });
            } else if err > max_error_m {
                issues.push(PrecisionIssue {
                    code: Code::WorldLocalExtent.as_str().into(),
                    kind: "pcg_chunk".into(),
                    id: chunk_id,
                    message: format!(
                        "PCG chunk {gid}/{ck} local f32 error {err:.6} m exceeds max_error_m {max_error_m:.6} m"
                    ),
                    max_coord_m: finite_or_none(max_local),
                    span_m: None,
                    limit_m: max_error_m,
                    error_m: err,
                });
            }
        }
    }

    issues.sort_by(|a, b| {
        a.code
            .cmp(&b.code)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.id.cmp(&b.id))
    });
    let issue_count = issues.len();
    let passed = issue_count == 0;

    Ok(PrecisionCheckOutput {
        passed,
        cell_m,
        max_error_m,
        max_world_coord_m: MAX_WORLD_COORD_M,
        max_local_extent_m: MAX_LOCAL_EXTENT_M,
        checked_entities,
        checked_meshes,
        checked_terrains,
        checked_pcg_chunks,
        worst_cell_error_m,
        issue_count,
        issues,
    })
}
