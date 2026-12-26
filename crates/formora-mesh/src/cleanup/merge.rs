//! `mesh.merge`: merge vertices by distance or to a single target position.
use super::{
    DEFAULT_TOLERANCE, MeshCounts, invalid_param, load_topology, mesh_err, resolve_ids,
    store_topology,
};
use crate::selection::SelectorInput;
use formora_core::mesh::topology::{Domain, Mesh, Vertex};
use formora_core::operation::{EditContext, Result};
use formora_core::scene::SelectionDomain;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Target position mode when merging all selected vertices into one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MergeTarget {
    Center,
    First,
    Last,
    Point,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MergeInput {
    /// Mesh asset ID.
    pub mesh: String,
    /// Optional vertex selector. When omitted, all vertices are selected.
    pub select: Option<SelectorInput>,
    /// Merge distance threshold in metres (default 0.0001). Used when `target` is omitted.
    pub by_distance: Option<f64>,
    /// Merge all selected vertices into a single target (`center`, `first`, `last`, or `point`).
    pub target: Option<MergeTarget>,
    /// Explicit `[x, y, z]` coordinates in metres when `target` is `point`.
    pub point: Option<[f64; 3]>,
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct MergeResult {
    pub mesh: String,
    pub asset: String,
    pub merged_vertices: usize,
    pub removed_vertices: usize,
    pub vertices: usize,
    pub edges: usize,
    pub faces: usize,
    pub corners: usize,
    pub euler_characteristic: i64,
}

fn uf_find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

fn uf_union(parent: &mut [usize], a: usize, b: usize) {
    let ra = uf_find(parent, a);
    let rb = uf_find(parent, b);
    if ra != rb {
        // Always keep the smaller index (earlier in creation/ID order) as root.
        parent[ra.max(rb)] = ra.min(rb);
    }
}

fn dist_sq(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

fn cell_key(p: [f64; 3], cell_size: f64) -> Option<(i64, i64, i64)> {
    const SAFE_BOUND: f64 = 1e15;
    let q = |v: f64| -> Option<i64> {
        let scaled = libm::floor(v / cell_size);
        if scaled.is_finite() && (-SAFE_BOUND..=SAFE_BOUND).contains(&scaled) {
            Some(scaled as i64)
        } else {
            None
        }
    };
    Some((q(p[0])?, q(p[1])?, q(p[2])?))
}

pub(crate) fn merge_by_distance(mesh: &mut Mesh, verts: &[Vertex], distance: f64) -> Result<usize> {
    if verts.len() < 2 {
        return Ok(0);
    }
    let n = verts.len();
    let mut parent: Vec<usize> = (0..n).collect();
    let positions: Vec<[f64; 3]> = verts.iter().map(|&v| mesh.position(v)).collect();
    let dist_limit_sq = distance * distance;

    if distance == 0.0 {
        // Exact bit-for-bit grouping using ordered map (normalizing -0.0 to +0.0).
        let norm = |x: f64| if x == 0.0 { 0u64 } else { x.to_bits() };
        let mut by_pos: BTreeMap<(u64, u64, u64), usize> = BTreeMap::new();
        for (i, &p) in positions.iter().enumerate() {
            let key = (norm(p[0]), norm(p[1]), norm(p[2]));
            if let Some(&first) = by_pos.get(&key) {
                uf_union(&mut parent, first, i);
            } else {
                by_pos.insert(key, i);
            }
        }
    } else {
        // Check whether all coordinates fit safely in the spatial hash grid.
        let keys: Option<Vec<(i64, i64, i64)>> =
            positions.iter().map(|&p| cell_key(p, distance)).collect();
        if let Some(keys) = keys {
            // Deterministic spatial grid with BTreeMap.
            let mut grid: BTreeMap<(i64, i64, i64), Vec<usize>> = BTreeMap::new();
            for (i, key) in keys.into_iter().enumerate() {
                for dz in -1i64..=1 {
                    for dy in -1i64..=1 {
                        for dx in -1i64..=1 {
                            if let (Some(nx), Some(ny), Some(nz)) = (
                                key.0.checked_add(dx),
                                key.1.checked_add(dy),
                                key.2.checked_add(dz),
                            ) {
                                if let Some(bucket) = grid.get(&(nx, ny, nz)) {
                                    for &j in bucket {
                                        if dist_sq(positions[i], positions[j]) <= dist_limit_sq {
                                            uf_union(&mut parent, j, i);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                grid.entry(key).or_default().push(i);
            }
        } else {
            // Fallback for extreme coordinate / tiny distance ratios where grid indices would overflow.
            for i in 0..n {
                for j in (i + 1)..n {
                    if dist_sq(positions[i], positions[j]) <= dist_limit_sq {
                        uf_union(&mut parent, i, j);
                    }
                }
            }
        }
    }

    // Group members by root index (sorted ascending by creation order).
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        let r = uf_find(&mut parent, i);
        groups.entry(r).or_default().push(i);
    }

    let mut removed = 0usize;
    for (_, members) in groups {
        if members.len() < 2 {
            continue;
        }
        let keep = verts[members[0]];
        let mut sum = [0.0f64; 3];
        for &m in &members {
            let p = positions[m];
            sum[0] += p[0];
            sum[1] += p[1];
            sum[2] += p[2];
        }
        let inv = 1.0 / (members.len() as f64);
        let centroid = [sum[0] * inv, sum[1] * inv, sum[2] * inv];
        let sources: Vec<(Vertex, f64)> = members.iter().map(|&m| (verts[m], 1.0)).collect();
        let _ = mesh.blend(keep, &sources);
        mesh.set_position(keep, centroid)
            .map_err(|e| mesh_err("/mesh", e))?;

        for &m in &members[1..] {
            let gone = verts[m];
            if mesh.contains(gone) && mesh.contains(keep) && keep != gone {
                mesh.join_vertices(keep, gone)
                    .map_err(|e| mesh_err("/mesh", e))?;
                removed += 1;
            }
        }
    }
    Ok(removed)
}

pub(crate) fn merge_op(cx: &mut EditContext, input: MergeInput) -> Result<MergeResult> {
    if let Some(d) = input.by_distance {
        if !d.is_finite() || d < 0.0 {
            return Err(invalid_param(
                "/by_distance",
                "by_distance must be finite and >= 0",
            ));
        }
    }
    if let Some(p) = input.point {
        if !p.iter().all(|v| v.is_finite()) {
            return Err(invalid_param("/point", "point coordinates must be finite"));
        }
    }
    if input.target.is_some() && input.by_distance.is_some() {
        return Err(invalid_param(
            "/by_distance",
            "by_distance and target are mutually exclusive",
        ));
    }
    if input.point.is_some() && !matches!(input.target, Some(MergeTarget::Point)) {
        return Err(invalid_param(
            "/point",
            "point is only allowed when target is 'point'",
        ));
    }
    if matches!(input.target, Some(MergeTarget::Point)) && input.point.is_none() {
        return Err(invalid_param(
            "/point",
            "point is required when target is 'point'",
        ));
    }

    let (mut mesh, rest) = load_topology(cx.scene(), &input.mesh)?;
    let selected_verts: Vec<Vertex> = match &input.select {
        Some(sel) => {
            let (_, ids) = resolve_ids(
                cx.scene(),
                &input.mesh,
                &mesh,
                sel,
                Some(SelectionDomain::Vertex),
                "/select",
            )?;
            ids.into_iter()
                .filter_map(|id| mesh.vertex(&id).ok())
                .collect()
        }
        None => mesh.vertices().collect(),
    };

    let before_v = mesh.count(Domain::Vertex);
    let removed = match input.target {
        None => {
            let dist = input.by_distance.unwrap_or(DEFAULT_TOLERANCE);
            merge_by_distance(&mut mesh, &selected_verts, dist)?
        }
        Some(target) => {
            if selected_verts.len() < 2 {
                0
            } else {
                let (keep, pos) = match target {
                    MergeTarget::First => {
                        let k = selected_verts[0];
                        (k, mesh.position(k))
                    }
                    MergeTarget::Last => {
                        let k = *selected_verts.last().unwrap();
                        (k, mesh.position(k))
                    }
                    MergeTarget::Center => {
                        let k = selected_verts[0];
                        let mut sum = [0.0f64; 3];
                        for &v in &selected_verts {
                            let p = mesh.position(v);
                            sum[0] += p[0];
                            sum[1] += p[1];
                            sum[2] += p[2];
                        }
                        let inv = 1.0 / (selected_verts.len() as f64);
                        (k, [sum[0] * inv, sum[1] * inv, sum[2] * inv])
                    }
                    MergeTarget::Point => (selected_verts[0], input.point.unwrap()),
                };
                let sources: Vec<(Vertex, f64)> =
                    selected_verts.iter().map(|&v| (v, 1.0)).collect();
                let _ = mesh.blend(keep, &sources);
                mesh.set_position(keep, pos)
                    .map_err(|e| mesh_err("/mesh", e))?;
                let mut count = 0usize;
                for &v in &selected_verts {
                    if v != keep && mesh.contains(v) && mesh.contains(keep) {
                        mesh.join_vertices(keep, v)
                            .map_err(|e| mesh_err("/mesh", e))?;
                        count += 1;
                    }
                }
                count
            }
        }
    };

    let after_v = mesh.count(Domain::Vertex);
    let counts = MeshCounts::of(&mesh);
    let asset = store_topology(cx, &input.mesh, mesh, rest);
    Ok(MergeResult {
        mesh: input.mesh,
        asset,
        merged_vertices: before_v.saturating_sub(after_v),
        removed_vertices: removed,
        vertices: counts.vertices,
        edges: counts.edges,
        faces: counts.faces,
        corners: counts.corners,
        euler_characteristic: counts.euler_characteristic,
    })
}
