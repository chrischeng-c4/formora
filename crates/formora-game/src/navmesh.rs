//! Clean-room deterministic navigation mesh generation, staleness hashing,
//! A* search, and funnel string-pulling (`nav.build`, `nav.path`).
//! Zero external navmesh dependencies; uses `libm`, `BTreeMap`/`BTreeSet`, and zero `unsafe`.
use formora_core::error::{Code, Error};
use formora_core::game::{
    DEFAULT_NAV_AGENT_HEIGHT, DEFAULT_NAV_AGENT_RADIUS, DEFAULT_NAV_CELL_SIZE,
    DEFAULT_NAV_MAX_SLOPE_DEGREES, DEFAULT_NAV_MAX_STEP, MAX_NAV_GRID_CELLS, NavMeshMeta,
    normalize_f64,
};
use formora_core::operation::Result;
use formora_core::scene::{EntityKind, Scene};
use formora_core::transforms::world_matrices_validated;
use formora_mesh::surfaces::Surfaces;
use glam::DVec3;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

/// Parameters for building a navigation mesh from static scene geometry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NavBuildParams {
    pub agent_radius: f64,
    pub agent_height: f64,
    pub max_slope_degrees: f64,
    pub max_step: f64,
    pub cell_size: f64,
}

impl Default for NavBuildParams {
    fn default() -> Self {
        Self {
            agent_radius: DEFAULT_NAV_AGENT_RADIUS,
            agent_height: DEFAULT_NAV_AGENT_HEIGHT,
            max_slope_degrees: DEFAULT_NAV_MAX_SLOPE_DEGREES,
            max_step: DEFAULT_NAV_MAX_STEP,
            cell_size: DEFAULT_NAV_CELL_SIZE,
        }
    }
}

impl NavBuildParams {
    pub fn validate(&self) -> Result<()> {
        let bad = |path, msg: &str| Err(Error::new(Code::InputInvalid, path, msg));
        if !self.agent_radius.is_finite() || self.agent_radius <= 0.0 || self.agent_radius > 100.0 {
            return bad("/agent_radius", "agent_radius must be finite in (0, 100]");
        }
        if !self.agent_height.is_finite() || self.agent_height <= 0.0 || self.agent_height > 100.0 {
            return bad("/agent_height", "agent_height must be finite in (0, 100]");
        }
        if !self.max_slope_degrees.is_finite() || !(0.0..=89.9).contains(&self.max_slope_degrees) {
            return bad(
                "/max_slope_degrees",
                "max_slope_degrees must be finite in [0, 89.9]",
            );
        }
        if !self.max_step.is_finite() || self.max_step < 0.0 || self.max_step > 100.0 {
            return bad("/max_step", "max_step must be finite in [0, 100]");
        }
        if !self.cell_size.is_finite() || self.cell_size <= 0.0 || self.cell_size > 100.0 {
            return bad("/cell_size", "cell_size must be finite in (0, 100]");
        }
        Ok(())
    }
}

/// Shared portal edge connecting two adjacent convex polygons.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NavPortal {
    pub neighbor: usize,
    pub a: [f64; 3],
    pub b: [f64; 3],
}

/// One convex walkable polygon (merged axis-aligned grid rectangle).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NavPolygon {
    /// Four CCW vertex indices into [`NavMeshData::vertices`].
    pub vertices: Vec<usize>,
    /// Centroid `[x, y, z]` in metres.
    pub center: [f64; 3],
    /// Minimum `[x, y, z]` world bounds in metres.
    pub min: [f64; 3],
    /// Maximum `[x, y, z]` world bounds in metres.
    pub max: [f64; 3],
    /// Neighbor portals sorted deterministically by ascending neighbor index.
    pub portals: Vec<NavPortal>,
}

/// Serialized deterministic navigation mesh stored as a content-addressed project asset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NavMeshData {
    pub schema_version: u32,
    pub agent_radius: f64,
    pub agent_height: f64,
    pub max_slope_degrees: f64,
    pub max_step: f64,
    pub cell_size: f64,
    pub cell_count: u64,
    pub geometry_sha256: String,
    pub vertices: Vec<[f64; 3]>,
    pub polygons: Vec<NavPolygon>,
}

/// Result of a pathfinding query (`nav.path`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NavPathResult {
    pub waypoints: Vec<[f64; 3]>,
    pub length: f64,
    pub polygon_path: Vec<usize>,
}

fn norm3(v: [f64; 3]) -> [f64; 3] {
    [
        normalize_f64(v[0]),
        normalize_f64(v[1]),
        normalize_f64(v[2]),
    ]
}

fn round_quantized(v: f64) -> f64 {
    normalize_f64((v * 1_000_000.0).round() / 1_000_000.0)
}

pub(crate) fn is_dynamic_entity(scene: &Scene, id: &str, door_entities: &BTreeSet<&str>) -> bool {
    if door_entities.contains(id) {
        return true;
    }
    if matches!(id, "robot" | "guard" | "target") {
        return true;
    }
    if let Some(comps) = scene.game.components.get(id) {
        if comps.character.is_some()
            || comps.velocity.is_some()
            || comps.trigger.is_some()
            || comps.perception.is_some()
            || comps.behavior_tree.is_some()
        {
            return true;
        }
    }
    false
}

/// Extracts world-space triangles from all static mesh entities in deterministic sorted ID order.
fn extract_static_triangles(scene: &Scene) -> Result<Vec<(String, [DVec3; 3])>> {
    let world =
        world_matrices_validated(scene).map_err(|e| Error::new(Code::SceneInvalid, "", e.0))?;
    let door_entities: BTreeSet<&str> = scene.doors.values().map(|d| d.entity.as_str()).collect();
    let mut surfaces = Surfaces::new(scene);
    let mut out = Vec::new();
    for (id, entity) in &scene.entities {
        if is_dynamic_entity(scene, id, &door_entities) {
            continue;
        }
        let EntityKind::Mesh { geometry, .. } = &entity.content else {
            continue;
        };
        let mat = world[id];
        let tris = surfaces
            .triangles(geometry)
            .map_err(|e| Error::new(Code::SceneInvalid, "", e.0))?;
        for tri in tris.iter() {
            let pts = tri.points.map(|p| mat.transform_point3(p));
            out.push((id.clone(), pts));
        }
    }
    Ok(out)
}

/// Computes the deterministic SHA-256 of canonical static scene geometry used for `nav.stale`.
pub fn static_geometry_sha256(scene: &Scene) -> Result<String> {
    let tris = extract_static_triangles(scene)?;
    let mut hasher = Sha256::new();
    for (id, pts) in &tris {
        hasher.update(id.as_bytes());
        hasher.update([0u8]);
        for p in pts {
            for c in [p.x, p.y, p.z] {
                let nc = normalize_f64(c);
                hasher.update(nc.to_le_bytes());
            }
        }
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

#[derive(Clone, Copy)]
struct SurfaceHit {
    z: f64,
    up: bool,
    slope_ok: bool,
}

#[derive(Clone, Copy)]
struct WallSpan {
    z_min: f64,
    z_max: f64,
}

#[derive(Clone, Copy)]
struct WalkSpan {
    z: f64,
    cx: usize,
    cy: usize,
    kept: bool,
}

#[derive(Clone, Copy)]
struct RectPoly {
    x0: usize,
    y0: usize,
    x1: usize, // exclusive cell index
    y1: usize, // exclusive cell index
    z_min: f64,
    z_max: f64,
    z_avg: f64,
    /// Corner Z values: (x0,y0), (x1,y0), (x1,y1), (x0,y1).
    corner_z: [f64; 4],
}

/// Builds a deterministic navigation mesh and canonical serialized JSON bytes from `scene`.
pub fn build_navmesh(scene: &Scene, params: NavBuildParams) -> Result<(NavMeshData, Vec<u8>)> {
    params.validate()?;
    let geometry_sha256 = static_geometry_sha256(scene)?;
    let tris = extract_static_triangles(scene)?;
    if tris.is_empty() {
        let data = NavMeshData {
            schema_version: 1,
            agent_radius: normalize_f64(params.agent_radius),
            agent_height: normalize_f64(params.agent_height),
            max_slope_degrees: normalize_f64(params.max_slope_degrees),
            max_step: normalize_f64(params.max_step),
            cell_size: normalize_f64(params.cell_size),
            cell_count: 0,
            geometry_sha256,
            vertices: Vec::new(),
            polygons: Vec::new(),
        };
        let bytes = serialize_navmesh(&data)?;
        return Ok((data, bytes));
    }

    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for (_, pts) in &tris {
        for p in pts {
            min_x = min_x.min(p.x);
            max_x = max_x.max(p.x);
            min_y = min_y.min(p.y);
            max_y = max_y.max(p.y);
        }
    }
    if !min_x.is_finite() || !max_x.is_finite() || !min_y.is_finite() || !max_y.is_finite() {
        return Err(Error::new(
            Code::SceneInvalid,
            "",
            "static scene geometry contains non-finite coordinates",
        ));
    }

    let cs = params.cell_size;
    let span_x = (max_x - min_x).max(0.0);
    let span_y = (max_y - min_y).max(0.0);
    let nx_f = libm::ceil(span_x / cs).max(1.0);
    let ny_f = libm::ceil(span_y / cs).max(1.0);
    if !nx_f.is_finite()
        || !ny_f.is_finite()
        || nx_f > (MAX_NAV_GRID_CELLS as f64)
        || ny_f > (MAX_NAV_GRID_CELLS as f64)
    {
        return Err(Error::new(
            Code::NavGridTooLarge,
            "/cell_size",
            format!("navigation heightfield grid exceeds limit of {MAX_NAV_GRID_CELLS} cells"),
        )
        .hint("increase cell_size or reduce static scene bounds"));
    }
    let nx = nx_f as u64;
    let ny = ny_f as u64;
    let cell_count = nx.checked_mul(ny).unwrap_or(u64::MAX);
    if cell_count > MAX_NAV_GRID_CELLS {
        return Err(Error::new(
            Code::NavGridTooLarge,
            "/cell_size",
            format!(
                "navigation heightfield grid ({nx} x {ny} = {cell_count} cells) exceeds limit of {MAX_NAV_GRID_CELLS}"
            ),
        )
        .hint("increase cell_size or reduce static scene bounds"));
    }

    let nx_u = nx as usize;
    let ny_u = ny as usize;
    let total = cell_count as usize;
    let mut hits: Vec<Vec<SurfaceHit>> = vec![Vec::new(); total];
    let mut walls: Vec<Vec<WallSpan>> = vec![Vec::new(); total];
    let cos_max_slope = libm::cos(params.max_slope_degrees * std::f64::consts::PI / 180.0);

    for (_, [a, b, c]) in &tris {
        let e1 = *b - *a;
        let e2 = *c - *a;
        let n = e1.cross(e2);
        let n_len = n.length();
        if n_len <= 1e-12 {
            continue;
        }
        let nu = n / n_len;

        let t_min_x = a.x.min(b.x).min(c.x);
        let t_max_x = a.x.max(b.x).max(c.x);
        let t_min_y = a.y.min(b.y).min(c.y);
        let t_max_y = a.y.max(b.y).max(c.y);
        let t_min_z = a.z.min(b.z).min(c.z);
        let t_max_z = a.z.max(b.z).max(c.z);

        let ix0 = libm::floor((t_min_x - min_x) / cs).max(0.0) as usize;
        let ix1 = (libm::floor((t_max_x - min_x) / cs).max(0.0) as usize).min(nx_u - 1);
        let iy0 = libm::floor((t_min_y - min_y) / cs).max(0.0) as usize;
        let iy1 = (libm::floor((t_max_y - min_y) / cs).max(0.0) as usize).min(ny_u - 1);

        if nu.z.abs() < 1e-4 {
            // Near-vertical wall face: mark cells whose center is close to the 2D edge segment.
            let segs = [(*a, *b), (*b, *c), (*c, *a)];
            let half_cell = cs * 0.5 + 1e-6;
            for cy in iy0..=iy1 {
                let wy = min_y + (cy as f64 + 0.5) * cs;
                for cx in ix0..=ix1 {
                    let wx = min_x + (cx as f64 + 0.5) * cs;
                    let on_wall = segs.iter().any(|(p0, p1)| {
                        dist_point_seg_2d(wx, wy, p0.x, p0.y, p1.x, p1.y) <= half_cell
                    });
                    if on_wall {
                        walls[cy * nx_u + cx].push(WallSpan {
                            z_min: t_min_z,
                            z_max: t_max_z,
                        });
                    }
                }
            }
            continue;
        }

        let up = nu.z > 0.0;
        let slope_ok = up && (nu.z >= cos_max_slope - 1e-9);
        let det = (b.y - c.y) * (a.x - c.x) + (c.x - b.x) * (a.y - c.y);
        if det.abs() <= 1e-12 {
            continue;
        }
        let inv_det = 1.0 / det;
        for cy in iy0..=iy1 {
            let wy = min_y + (cy as f64 + 0.5) * cs;
            for cx in ix0..=ix1 {
                let wx = min_x + (cx as f64 + 0.5) * cs;
                let l1 = ((b.y - c.y) * (wx - c.x) + (c.x - b.x) * (wy - c.y)) * inv_det;
                let l2 = ((c.y - a.y) * (wx - c.x) + (a.x - c.x) * (wy - c.y)) * inv_det;
                let l3 = 1.0 - l1 - l2;
                let eps = 1e-7;
                if l1 >= -eps && l2 >= -eps && l3 >= -eps {
                    let z = l1 * a.z + l2 * b.z + l3 * c.z;
                    hits[cy * nx_u + cx].push(SurfaceHit { z, up, slope_ok });
                }
            }
        }
    }

    // Extract walkable spans with solid-interior, ceiling-clearance, and wall-face checks.
    let mut cell_spans: Vec<Vec<usize>> = vec![Vec::new(); total];
    let mut spans: Vec<WalkSpan> = Vec::new();
    for cy in 0..ny_u {
        for cx in 0..nx_u {
            let idx = cy * nx_u + cx;
            let list = &mut hits[idx];
            if list.is_empty() {
                continue;
            }
            list.sort_by(|a, b| a.z.total_cmp(&b.z).then_with(|| a.up.cmp(&b.up)));
            // Deduplicate coincident hits along shared triangle diagonals so a flat surface
            // split into two triangles never creates a spurious double layer or blocks itself.
            list.dedup_by(|b, a| a.up == b.up && (a.z - b.z).abs() <= 1e-5);
            for i in 0..list.len() {
                let h = list[i];
                if !h.up || !h.slope_ok {
                    continue;
                }
                // Check next surface above `h.z`.
                let mut blocked = false;
                for above in &list[(i + 1)..] {
                    if above.z <= h.z + 1e-4 {
                        continue;
                    }
                    if above.up {
                        // Hit top of an enclosing solid volume from underneath -> inside solid.
                        blocked = true;
                        break;
                    }
                    // Downward ceiling face -> require agent_height overhead clearance.
                    if above.z - h.z < params.agent_height - 1e-6 {
                        blocked = true;
                    }
                    break;
                }
                if blocked {
                    continue;
                }
                // Check vertical wall faces rising more than `max_step` above this span.
                for w in &walls[idx] {
                    if w.z_max > h.z + params.max_step + 1e-4
                        && w.z_min < h.z + params.agent_height - 1e-4
                    {
                        blocked = true;
                        break;
                    }
                }
                if blocked {
                    continue;
                }
                let sid = spans.len();
                spans.push(WalkSpan {
                    z: h.z,
                    cx,
                    cy,
                    kept: true,
                });
                cell_spans[idx].push(sid);
            }
        }
    }

    // Build exact Euclidean erosion mask around non-walkable / drop-off boundaries.
    // Using `agent_radius + 0.5 * cs` guarantees polygon edges remain at least `agent_radius`
    // from solid wall faces even when wall faces fall inside the outer half of a blocked cell.
    let erode_dist = params.agent_radius + 0.5 * cs;
    let erode_cells = libm::ceil(erode_dist / cs) as isize;
    let erode_sq = erode_dist * erode_dist - 1e-9;
    let mut offsets: Vec<(isize, isize)> = Vec::new();
    for dy in -erode_cells..=erode_cells {
        for dx in -erode_cells..=erode_cells {
            if dx == 0 && dy == 0 {
                continue;
            }
            let d2 = ((dx as f64) * cs).powi(2) + ((dy as f64) * cs).powi(2);
            if d2 <= erode_sq {
                offsets.push((dx, dy));
            }
        }
    }

    // Identify spans that have a missing 4-neighbor (boundary / drop-off / wall / step > max_step).
    let is_linked = |sid: usize, ncx: isize, ncy: isize| -> bool {
        if ncx < 0 || ncy < 0 || ncx >= nx_u as isize || ncy >= ny_u as isize {
            return false;
        }
        let sz = spans[sid].z;
        cell_spans[(ncy as usize) * nx_u + (ncx as usize)]
            .iter()
            .any(|&nid| (spans[nid].z - sz).abs() <= params.max_step + 1e-6)
    };

    let mut is_boundary = vec![false; spans.len()];
    for sid in 0..spans.len() {
        let s = spans[sid];
        let cx = s.cx as isize;
        let cy = s.cy as isize;
        if !is_linked(sid, cx - 1, cy)
            || !is_linked(sid, cx + 1, cy)
            || !is_linked(sid, cx, cy - 1)
            || !is_linked(sid, cx, cy + 1)
        {
            is_boundary[sid] = true;
        }
    }

    // Erode spans within `erode_dist` of any missing/unlinked cell (including world boundary).
    for sid in 0..spans.len() {
        let s = spans[sid];
        if is_boundary[sid] {
            spans[sid].kept = false;
            continue;
        }
        let cx = s.cx as isize;
        let cy = s.cy as isize;
        let mut drop = false;
        for &(dx, dy) in &offsets {
            let ncx = cx + dx;
            let ncy = cy + dy;
            if ncx < 0 || ncy < 0 || ncx >= nx_u as isize || ncy >= ny_u as isize {
                drop = true;
                break;
            }
            let nidx = (ncy as usize) * nx_u + (ncx as usize);
            let linked = cell_spans[nidx]
                .iter()
                .any(|&nid| (spans[nid].z - s.z).abs() <= params.max_step + 1e-6);
            if !linked {
                drop = true;
                break;
            }
        }
        if drop {
            spans[sid].kept = false;
        }
    }

    // Greedy deterministic maximal-rectangle merging over surviving spans.
    let mut visited = vec![false; spans.len()];
    let mut rects: Vec<RectPoly> = Vec::new();
    let slope_merge_tol = (cs * 2.0 + params.max_step).max(0.05);

    let find_unvisited_connected =
        |cx: usize, cy: usize, ref_z: f64, visited: &[bool]| -> Option<usize> {
            cell_spans[cy * nx_u + cx].iter().copied().find(|&sid| {
                spans[sid].kept && !visited[sid] && (spans[sid].z - ref_z).abs() <= slope_merge_tol
            })
        };

    for cy in 0..ny_u {
        for cx in 0..nx_u {
            let idx = cy * nx_u + cx;
            for &sid in &cell_spans[idx] {
                if !spans[sid].kept || visited[sid] {
                    continue;
                }
                let start_z = spans[sid].z;
                // Expand width along +X while height stays step-connected.
                let mut x1 = cx + 1;
                let mut prev_z = start_z;
                let mut row_sids = vec![sid];
                while x1 < nx_u {
                    let next = cell_spans[cy * nx_u + x1].iter().copied().find(|&nid| {
                        spans[nid].kept
                            && !visited[nid]
                            && (spans[nid].z - prev_z).abs() <= params.max_step + 1e-6
                            && (spans[nid].z - start_z).abs() <= slope_merge_tol
                    });
                    let Some(nid) = next else { break };
                    prev_z = spans[nid].z;
                    row_sids.push(nid);
                    x1 += 1;
                }
                // Expand height along +Y while entire row stays connected.
                let mut y1 = cy + 1;
                let mut all_sids = row_sids;
                while y1 < ny_u {
                    let prev_row_start = all_sids.len() - (x1 - cx);
                    let mut next_row = Vec::with_capacity(x1 - cx);
                    let mut ok = true;
                    for rx in cx..x1 {
                        let ref_z = spans[all_sids[prev_row_start + (rx - cx)]].z;
                        if let Some(nid) = find_unvisited_connected(rx, y1, ref_z, &visited) {
                            if (spans[nid].z - ref_z).abs() <= params.max_step + 1e-6
                                && (spans[nid].z - start_z).abs() <= slope_merge_tol
                            {
                                next_row.push(nid);
                            } else {
                                ok = false;
                                break;
                            }
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    if !ok {
                        break;
                    }
                    all_sids.extend(next_row);
                    y1 += 1;
                }
                let mut z_min = f64::INFINITY;
                let mut z_max = f64::NEG_INFINITY;
                let mut z_sum = 0.0;
                for &id in &all_sids {
                    visited[id] = true;
                    let sz = spans[id].z;
                    z_min = z_min.min(sz);
                    z_max = z_max.max(sz);
                    z_sum += sz;
                }
                let z_avg = z_sum / (all_sids.len() as f64);
                let w = x1 - cx;
                let h = y1 - cy;
                let c00 = spans[all_sids[0]].z;
                let c10 = spans[all_sids[w - 1]].z;
                let c01 = spans[all_sids[(h - 1) * w]].z;
                let c11 = spans[all_sids[(h - 1) * w + (w - 1)]].z;
                rects.push(RectPoly {
                    x0: cx,
                    y0: cy,
                    x1,
                    y1,
                    z_min,
                    z_max,
                    z_avg,
                    corner_z: [c00, c10, c11, c01],
                });
            }
        }
    }

    // Build deduplicated vertex table and polygon records.
    let mut vertices: Vec<[f64; 3]> = Vec::new();
    let mut vert_index = |p: [f64; 3]| -> usize {
        let q = [
            round_quantized(p[0]),
            round_quantized(p[1]),
            round_quantized(p[2]),
        ];
        if let Some(idx) = vertices.iter().position(|v| *v == q) {
            return idx;
        }
        let idx = vertices.len();
        vertices.push(q);
        idx
    };

    let mut polygons: Vec<NavPolygon> = Vec::with_capacity(rects.len());
    for r in &rects {
        let wx0 = min_x + (r.x0 as f64) * cs;
        let wx1 = min_x + (r.x1 as f64) * cs;
        let wy0 = min_y + (r.y0 as f64) * cs;
        let wy1 = min_y + (r.y1 as f64) * cs;
        let v0 = vert_index([wx0, wy0, r.corner_z[0]]);
        let v1 = vert_index([wx1, wy0, r.corner_z[1]]);
        let v2 = vert_index([wx1, wy1, r.corner_z[2]]);
        let v3 = vert_index([wx0, wy1, r.corner_z[3]]);
        polygons.push(NavPolygon {
            vertices: vec![v0, v1, v2, v3],
            center: norm3([
                round_quantized(0.5 * (wx0 + wx1)),
                round_quantized(0.5 * (wy0 + wy1)),
                round_quantized(r.z_avg),
            ]),
            min: norm3([
                round_quantized(wx0),
                round_quantized(wy0),
                round_quantized(r.z_min),
            ]),
            max: norm3([
                round_quantized(wx1),
                round_quantized(wy1),
                round_quantized(r.z_max),
            ]),
            portals: Vec::new(),
        });
    }

    // Extract exact shared portals (including partial T-junction overlaps) using integer grid coords.
    let step_tol = params.max_step + 1e-6;
    for i in 0..rects.len() {
        for j in (i + 1)..rects.len() {
            let a = rects[i];
            let b = rects[j];
            if (a.z_avg - b.z_avg).abs() > step_tol
                && (a.z_min - b.z_max).abs() > step_tol
                && (b.z_min - a.z_max).abs() > step_tol
            {
                continue;
            }
            let z_mid = round_quantized(0.5 * (a.z_avg + b.z_avg));
            let portal = if a.x1 == b.x0 || b.x1 == a.x0 {
                let gx = if a.x1 == b.x0 { a.x1 } else { b.x1 };
                let y_lo = a.y0.max(b.y0);
                let y_hi = a.y1.min(b.y1);
                if y_hi > y_lo {
                    let wx = round_quantized(min_x + (gx as f64) * cs);
                    let wy0 = round_quantized(min_y + (y_lo as f64) * cs);
                    let wy1 = round_quantized(min_y + (y_hi as f64) * cs);
                    Some(([wx, wy0, z_mid], [wx, wy1, z_mid]))
                } else {
                    None
                }
            } else if a.y1 == b.y0 || b.y1 == a.y0 {
                let gy = if a.y1 == b.y0 { a.y1 } else { b.y1 };
                let x_lo = a.x0.max(b.x0);
                let x_hi = a.x1.min(b.x1);
                if x_hi > x_lo {
                    let wy = round_quantized(min_y + (gy as f64) * cs);
                    let wx0 = round_quantized(min_x + (x_lo as f64) * cs);
                    let wx1 = round_quantized(min_x + (x_hi as f64) * cs);
                    Some(([wx0, wy, z_mid], [wx1, wy, z_mid]))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some((pa, pb)) = portal {
                polygons[i].portals.push(NavPortal {
                    neighbor: j,
                    a: pa,
                    b: pb,
                });
                polygons[j].portals.push(NavPortal {
                    neighbor: i,
                    a: pa,
                    b: pb,
                });
            }
        }
    }
    for poly in &mut polygons {
        poly.portals.sort_by_key(|p| p.neighbor);
    }

    let data = NavMeshData {
        schema_version: 1,
        agent_radius: normalize_f64(params.agent_radius),
        agent_height: normalize_f64(params.agent_height),
        max_slope_degrees: normalize_f64(params.max_slope_degrees),
        max_step: normalize_f64(params.max_step),
        cell_size: normalize_f64(params.cell_size),
        cell_count,
        geometry_sha256,
        vertices,
        polygons,
    };
    let bytes = serialize_navmesh(&data)?;
    Ok((data, bytes))
}

fn serialize_navmesh(data: &NavMeshData) -> Result<Vec<u8>> {
    let mut val = serde_json::to_value(data).map_err(|e| {
        Error::new(
            Code::SceneInvalid,
            "",
            format!("navmesh serialization failed: {e}"),
        )
    })?;
    val.sort_all_objects();
    serde_json::to_vec(&val).map_err(|e| {
        Error::new(
            Code::SceneInvalid,
            "",
            format!("navmesh JSON encoding failed: {e}"),
        )
    })
}

pub fn load_navmesh(bytes: &[u8]) -> Result<NavMeshData> {
    let data: NavMeshData = serde_json::from_slice(bytes).map_err(|e| {
        Error::new(
            Code::ProjectCorrupt,
            "",
            format!("stored navmesh asset is corrupt: {e}"),
        )
    })?;
    let corrupt = |msg: String| Err(Error::new(Code::ProjectCorrupt, "", msg));
    if data.schema_version != 1 {
        return corrupt(format!(
            "unsupported navmesh schema_version {}",
            data.schema_version
        ));
    }
    if !data.agent_radius.is_finite()
        || data.agent_radius <= 0.0
        || !data.agent_height.is_finite()
        || data.agent_height <= 0.0
        || !data.max_slope_degrees.is_finite()
        || !(0.0..=89.9).contains(&data.max_slope_degrees)
        || !data.max_step.is_finite()
        || data.max_step < 0.0
        || !data.cell_size.is_finite()
        || data.cell_size <= 0.0
        || data.cell_count > MAX_NAV_GRID_CELLS
    {
        return corrupt("stored navmesh asset has invalid build parameters".into());
    }
    let finite3 = |p: &[f64; 3]| p.iter().all(|c| c.is_finite());
    for (vi, v) in data.vertices.iter().enumerate() {
        if !finite3(v) {
            return corrupt(format!("stored navmesh vertex {vi} is non-finite"));
        }
    }
    let vert_count = data.vertices.len();
    let poly_count = data.polygons.len();
    for (pi, poly) in data.polygons.iter().enumerate() {
        if !finite3(&poly.center) || !finite3(&poly.min) || !finite3(&poly.max) {
            return corrupt(format!("stored navmesh polygon {pi} has non-finite bounds"));
        }
        for &vi in &poly.vertices {
            if vi >= vert_count {
                return corrupt(format!(
                    "stored navmesh polygon {pi} references out-of-bounds vertex {vi}"
                ));
            }
        }
        for portal in &poly.portals {
            if portal.neighbor >= poly_count {
                return corrupt(format!(
                    "stored navmesh polygon {pi} portal references out-of-bounds neighbor {}",
                    portal.neighbor
                ));
            }
            if !finite3(&portal.a) || !finite3(&portal.b) {
                return corrupt(format!(
                    "stored navmesh polygon {pi} has non-finite portal endpoint"
                ));
            }
        }
    }
    Ok(data)
}

pub fn meta_from_navmesh(asset: String, data: &NavMeshData) -> NavMeshMeta {
    NavMeshMeta {
        asset,
        geometry_sha256: data.geometry_sha256.clone(),
        agent_radius: data.agent_radius,
        agent_height: data.agent_height,
        max_slope_degrees: data.max_slope_degrees,
        max_step: data.max_step,
        cell_size: data.cell_size,
        polygon_count: data.polygons.len(),
        vertex_count: data.vertices.len(),
        cell_count: data.cell_count,
    }
}

fn dist_point_seg_2d(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    let abx = bx - ax;
    let aby = by - ay;
    let len_sq = abx * abx + aby * aby;
    let t = if len_sq <= 1e-12 {
        0.0
    } else {
        (((px - ax) * abx + (py - ay) * aby) / len_sq).clamp(0.0, 1.0)
    };
    let cx = ax + t * abx;
    let cy = ay + t * aby;
    libm::sqrt((px - cx).powi(2) + (py - cy).powi(2))
}

fn dist3(a: [f64; 3], b: [f64; 3]) -> f64 {
    libm::sqrt((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2))
}

fn tri_area2(a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn locate_polygon(mesh: &NavMeshData, point: [f64; 3]) -> Option<usize> {
    let eps = 1e-4;
    let z_tol = mesh.max_step.max(0.5) + 0.25;
    let mut best: Option<(f64, usize)> = None;
    for (idx, poly) in mesh.polygons.iter().enumerate() {
        if point[0] >= poly.min[0] - eps
            && point[0] <= poly.max[0] + eps
            && point[1] >= poly.min[1] - eps
            && point[1] <= poly.max[1] + eps
        {
            let z_dist = if point[2] < poly.min[2] {
                poly.min[2] - point[2]
            } else if point[2] > poly.max[2] {
                point[2] - poly.max[2]
            } else {
                0.0
            };
            if z_dist <= z_tol {
                let better = best.is_none_or(|(bz, bi)| {
                    z_dist < bz - 1e-9 || ((z_dist - bz).abs() <= 1e-9 && idx < bi)
                });
                if better {
                    best = Some((z_dist, idx));
                }
            }
        }
    }
    best.map(|(_, idx)| idx)
}

#[derive(Clone, Copy, Debug)]
struct OrderedF64(f64);

impl PartialEq for OrderedF64 {
    fn eq(&self, other: &Self) -> bool {
        self.0.total_cmp(&other.0).is_eq()
    }
}
impl Eq for OrderedF64 {}
impl PartialOrd for OrderedF64 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for OrderedF64 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

/// Finds a deterministic shortest path using A* (ascending polygon index tie-breaking)
/// and string-pulls it across shared polygon portals using the funnel algorithm.
pub fn find_path(mesh: &NavMeshData, from: [f64; 3], to: [f64; 3]) -> Result<NavPathResult> {
    if !from.iter().all(|v| v.is_finite()) || !to.iter().all(|v| v.is_finite()) {
        return Err(Error::new(
            Code::InputInvalid,
            "",
            "path endpoints must be finite coordinates",
        ));
    }
    let start_poly = locate_polygon(mesh, from).ok_or_else(|| {
        Error::new(
            Code::NavPointOffMesh,
            "/from",
            format!("start point {from:?} is not on the navigation mesh"),
        )
        .hint("move start point onto a walkable navmesh region")
    })?;
    let goal_poly = locate_polygon(mesh, to).ok_or_else(|| {
        Error::new(
            Code::NavPointOffMesh,
            "/to",
            format!("goal point {to:?} is not on the navigation mesh"),
        )
        .hint("move goal point onto a walkable navmesh region")
    })?;

    if start_poly == goal_poly {
        let waypoints = if dist3(from, to) <= 1e-9 {
            vec![norm3(from)]
        } else {
            vec![norm3(from), norm3(to)]
        };
        let length = path_length(&waypoints);
        return Ok(NavPathResult {
            waypoints,
            length,
            polygon_path: vec![start_poly],
        });
    }

    // Deterministic A*: tie-break strictly by ascending polygon index.
    let n = mesh.polygons.len();
    let mut g_score = vec![f64::INFINITY; n];
    let mut parent = vec![usize::MAX; n];
    let mut closed = vec![false; n];
    let mut open: BTreeSet<(OrderedF64, OrderedF64, usize)> = BTreeSet::new();

    g_score[start_poly] = 0.0;
    let h0 = dist3(mesh.polygons[start_poly].center, to);
    open.insert((OrderedF64(h0), OrderedF64(0.0), start_poly));

    let mut found = false;
    while let Some((_, _, current)) = open.pop_first() {
        if closed[current] {
            continue;
        }
        closed[current] = true;
        if current == goal_poly {
            found = true;
            break;
        }
        let cur_center = mesh.polygons[current].center;
        for portal in &mesh.polygons[current].portals {
            let next = portal.neighbor;
            if next >= n || closed[next] {
                continue;
            }
            let next_center = mesh.polygons[next].center;
            let tentative_g = g_score[current] + dist3(cur_center, next_center);
            if tentative_g + 1e-12 < g_score[next] {
                g_score[next] = tentative_g;
                parent[next] = current;
                let h = dist3(next_center, to);
                open.insert((OrderedF64(tentative_g + h), OrderedF64(tentative_g), next));
            }
        }
    }

    if !found {
        return Err(Error::new(
            Code::NavNoPath,
            "",
            format!("no walkable path from {from:?} to {to:?}"),
        ));
    }

    let mut corridor = Vec::new();
    let mut cur = goal_poly;
    corridor.push(cur);
    while cur != start_poly {
        cur = parent[cur];
        corridor.push(cur);
    }
    corridor.reverse();

    // Build ordered (left, right) portal list relative to corridor direction.
    let mut portals: Vec<([f64; 3], [f64; 3])> = Vec::with_capacity(corridor.len() + 1);
    portals.push((norm3(from), norm3(from)));
    for pair in corridor.windows(2) {
        let a = pair[0];
        let b = pair[1];
        let Some(portal) = mesh.polygons[a].portals.iter().find(|p| p.neighbor == b) else {
            continue;
        };
        let ca = mesh.polygons[a].center;
        let cb = mesh.polygons[b].center;
        let mid = [
            0.5 * (portal.a[0] + portal.b[0]),
            0.5 * (portal.a[1] + portal.b[1]),
        ];
        let dx = cb[0] - ca[0];
        let dy = cb[1] - ca[1];
        let side = dx * (portal.a[1] - mid[1]) - dy * (portal.a[0] - mid[0]);
        if side >= 0.0 {
            portals.push((portal.a, portal.b));
        } else {
            portals.push((portal.b, portal.a));
        }
    }
    portals.push((norm3(to), norm3(to)));

    let waypoints = string_pull_funnel(&portals);
    let length = path_length(&waypoints);
    Ok(NavPathResult {
        waypoints,
        length,
        polygon_path: corridor,
    })
}

fn same_xy(a: [f64; 3], b: [f64; 3]) -> bool {
    (a[0] - b[0]).abs() <= 1e-6 && (a[1] - b[1]).abs() <= 1e-6
}

fn string_pull_funnel(portals: &[([f64; 3], [f64; 3])]) -> Vec<[f64; 3]> {
    if portals.is_empty() {
        return Vec::new();
    }
    let mut pts = Vec::new();
    let mut apex = portals[0].0;
    let mut left = portals[0].0;
    let mut right = portals[0].1;
    let mut left_idx = 0usize;
    let mut right_idx = 0usize;
    pts.push(apex);

    let mut i = 1usize;
    while i < portals.len() {
        let (p_left, p_right) = portals[i];

        // Tighten right edge inward (CCW in Z-up right-handed XY: tri_area2 >= 0).
        if tri_area2(apex, right, p_right) >= 0.0 {
            if same_xy(apex, right) || tri_area2(apex, left, p_right) < 0.0 {
                right = p_right;
                right_idx = i;
            } else {
                // Right crossed over left -> emit left vertex as new apex.
                if pts.last().is_none_or(|last| !same_xy(*last, left)) {
                    pts.push(norm3(left));
                }
                apex = left;
                let apex_idx = left_idx;
                left = apex;
                right = apex;
                left_idx = apex_idx;
                right_idx = apex_idx;
                i = apex_idx + 1;
                continue;
            }
        }

        // Tighten left edge inward (CW in Z-up right-handed XY: tri_area2 <= 0).
        if tri_area2(apex, left, p_left) <= 0.0 {
            if same_xy(apex, left) || tri_area2(apex, right, p_left) > 0.0 {
                left = p_left;
                left_idx = i;
            } else {
                // Left crossed over right -> emit right vertex as new apex.
                if pts.last().is_none_or(|last| !same_xy(*last, right)) {
                    pts.push(norm3(right));
                }
                apex = right;
                let apex_idx = right_idx;
                left = apex;
                right = apex;
                left_idx = apex_idx;
                right_idx = apex_idx;
                i = apex_idx + 1;
                continue;
            }
        }

        i += 1;
    }

    let goal = portals[portals.len() - 1].0;
    if pts.last().is_none_or(|last| !same_xy(*last, goal)) {
        pts.push(norm3(goal));
    }
    pts
}

fn path_length(waypoints: &[[f64; 3]]) -> f64 {
    normalize_f64(waypoints.windows(2).map(|w| dist3(w[0], w[1])).sum())
}

#[cfg(test)]
mod tests {
    use super::*;
    use formora_core::scene::{Entity, Geometry, Transform};

    #[test]
    fn regression_load_navmesh_rejects_corrupt_schema_oob_indices_and_non_finite() {
        let base = NavMeshData {
            schema_version: 1,
            agent_radius: 0.3,
            agent_height: 1.8,
            max_slope_degrees: 45.0,
            max_step: 0.3,
            cell_size: 0.1,
            cell_count: 4,
            geometry_sha256: "0".repeat(64),
            vertices: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
            ],
            polygons: vec![NavPolygon {
                vertices: vec![0, 1, 2, 3],
                center: [0.5, 0.5, 0.0],
                min: [0.0, 0.0, 0.0],
                max: [1.0, 1.0, 0.0],
                portals: vec![],
            }],
        };

        // Bad schema_version.
        let mut bad_ver = base.clone();
        bad_ver.schema_version = 99;
        let bytes = serde_json::to_vec(&bad_ver).unwrap();
        let err = load_navmesh(&bytes).unwrap_err();
        assert_eq!(err.code, Code::ProjectCorrupt);

        // Out-of-bounds portal.neighbor.
        let mut bad_neighbor = base.clone();
        bad_neighbor.polygons[0].portals.push(NavPortal {
            neighbor: 999,
            a: [1.0, 0.0, 0.0],
            b: [1.0, 1.0, 0.0],
        });
        let bytes = serde_json::to_vec(&bad_neighbor).unwrap();
        let err = load_navmesh(&bytes).unwrap_err();
        assert_eq!(err.code, Code::ProjectCorrupt);

        // Out-of-bounds vertex index.
        let mut bad_vert = base.clone();
        bad_vert.polygons[0].vertices[0] = 42;
        let bytes = serde_json::to_vec(&bad_vert).unwrap();
        let err = load_navmesh(&bytes).unwrap_err();
        assert_eq!(err.code, Code::ProjectCorrupt);

        // Invalid parameter (cell_size <= 0).
        let mut bad_param = base;
        bad_param.cell_size = 0.0;
        let bytes = serde_json::to_vec(&bad_param).unwrap();
        let err = load_navmesh(&bytes).unwrap_err();
        assert_eq!(err.code, Code::ProjectCorrupt);
    }

    #[test]
    fn regression_x_sloped_ramp_merges_rows_using_column_reference() {
        let mut scene = Scene::default();
        // 3 m wide ramp sloped 15 deg along X (total X rise ~0.77 m; per-cell rise ~0.026 m).
        // With max_step = 0.2 and cell_size = 0.1, slope_merge_tol = 0.4, so X-span merges
        // ~1.5 m (~0.4 m rise > max_step 0.2 m). Y-expansion MUST compare each column `rx`
        // against row `y1 - 1` column `rx`, NOT column `cx`.
        let rad = 15.0_f64.to_radians();
        let ry = -rad;
        scene.entities.insert(
            "ramp".into(),
            Entity {
                name: "Ramp".into(),
                parent: None,
                transform: Transform {
                    translation: [0.0, 0.0, 1.0],
                    rotation: [0.0, libm::sin(ry * 0.5), 0.0, libm::cos(ry * 0.5)].into(),
                    ..Transform::default()
                },
                content: EntityKind::Mesh {
                    geometry: Geometry::Plane { size: [3.0, 3.0] },
                    material: None,
                },
            },
        );
        let (mesh, _) = build_navmesh(
            &scene,
            NavBuildParams {
                agent_radius: 0.2,
                agent_height: 1.8,
                max_slope_degrees: 45.0,
                max_step: 0.2,
                cell_size: 0.1,
            },
        )
        .unwrap();
        // With the bug, every Y row breaks into a separate 1-cell-tall strip (>= 15 polygons).
        // With the column-indexed ref_z fix, the ramp merges into <= 4 tall polygons.
        assert!(
            mesh.polygons.len() <= 4,
            "expected X-sloped ramp to merge along Y into <= 4 polygons, got {}",
            mesh.polygons.len()
        );
    }
}
