//! Pure coordinate-hashed PCG point generation, R-round deterministic local priority MIS
//! Poisson dart-throwing, noise density, transforms, and normal alignment.
use crate::noise::splitmix64;
use core::f64::consts::{PI, TAU};
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use formora_core::pcg::{POISSON_CANDIDATES_PER_CELL, POISSON_ROUNDS};

/// Upper bound on Poisson grid cells allocated per chunk evaluation.
pub const MAX_POISSON_CELLS: u64 = 16_000_000;
/// Upper bound on jitter grid cells evaluated per chunk.
pub const MAX_JITTER_CELLS: u64 = 16_000_000;

/// Live point state flowing through `PointStream` nodes.
#[derive(Debug, Clone, Copy)]
pub struct PointState {
    pub wx: f64,
    pub wy: f64,
    pub wz: f64,
    pub normal: [f64; 3],
    pub slope_degrees: f64,
    /// Unit quaternion `[x, y, z, w]`.
    pub rotation: [f64; 4],
    pub scale: [f64; 3],
    /// Coordinate-derived deterministic identity `(node_salt, cx, cy, k)`.
    pub origin_seed: u64,
    pub cx: i64,
    pub cy: i64,
    pub k: u32,
}

/// Mixes `seed`, `node_id`, and optional `seed_offset` into a stable 64-bit node seed.
pub fn hash_node_seed(seed: u64, node_id: &str, seed_offset: u64) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &b in node_id.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    splitmix64(h ^ splitmix64(seed) ^ splitmix64(seed_offset.wrapping_add(0x9e37_79b9_7f4a_7c15)))
}

/// Pure hash of `(node_seed, cx, cy, k, salt)` -> `u64`.
#[inline]
pub fn hash_point_u64(node_seed: u64, cx: i64, cy: i64, k: u32, salt: u64) -> u64 {
    let a = splitmix64(node_seed ^ salt.wrapping_mul(0x517c_c1b7_2722_0a95));
    let b = splitmix64((cx as u64).wrapping_add(a.rotate_left(17)));
    let c = splitmix64((cy as u64).wrapping_add(b.rotate_left(31)));
    splitmix64(u64::from(k) ^ c.rotate_left(13))
}

/// Pure hash of `(node_seed, cx, cy, k, salt)` -> uniform `f64` in `[0.0, 1.0)`.
#[inline]
pub fn hash_point_f64(node_seed: u64, cx: i64, cy: i64, k: u32, salt: u64) -> f64 {
    ((hash_point_u64(node_seed, cx, cy, k, salt) >> 11) as f64) * (1.0 / ((1_u64 << 53) as f64))
}

/// Intersects two `[min_x, min_y, max_x, max_y]` rects; returns `None` if empty.
pub fn intersect_rect(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let min_x = a[0].max(b[0]);
    let min_y = a[1].max(b[1]);
    let max_x = a[2].min(b[2]);
    let max_y = a[3].min(b[3]);
    if min_x > max_x || min_y > max_y {
        None
    } else {
        Some([min_x, min_y, max_x, max_y])
    }
}

#[inline]
fn rect_contains_closed(r: [f64; 4], x: f64, y: f64) -> bool {
    x >= r[0] && x <= r[2] && y >= r[1] && y <= r[3]
}

/// Generates deterministic `jitter_grid` candidate points inside `eval_rect` ∩ `surface_bounds`.
pub fn generate_jitter_grid(
    node_seed: u64,
    density: f64,
    surface_bounds: [f64; 4],
    eval_rect: [f64; 4],
) -> Result<Vec<PointState>> {
    let Some(dom) = intersect_rect(surface_bounds, eval_rect) else {
        return Ok(Vec::new());
    };
    let cell = 1.0 / libm::sqrt(density);
    let cx0 = libm::floor(dom[0] / cell) as i64;
    let cx1 = libm::floor(dom[2] / cell) as i64;
    let cy0 = libm::floor(dom[1] / cell) as i64;
    let cy1 = libm::floor(dom[3] / cell) as i64;
    let nx = (cx1 as i128 - cx0 as i128 + 1).max(0) as u64;
    let ny = (cy1 as i128 - cy0 as i128 + 1).max(0) as u64;
    let total_cells = nx.checked_mul(ny).ok_or_else(|| {
        Error::new(
            Code::PcgInstanceLimit,
            "",
            "jitter_grid cell count overflows u64",
        )
    })?;
    if total_cells > MAX_JITTER_CELLS {
        return Err(Error::new(
            Code::PcgInstanceLimit,
            "",
            format!(
                "jitter_grid requires {total_cells} cells, exceeding safety limit {MAX_JITTER_CELLS}"
            ),
        ));
    }
    let mut out = Vec::with_capacity((total_cells as usize).min(16_384));
    for cy in cy0..=cy1 {
        for cx in cx0..=cx1 {
            let u = hash_point_f64(node_seed, cx, cy, 0, 0);
            let v = hash_point_f64(node_seed, cx, cy, 0, 1);
            let wx = (cx as f64 + u) * cell;
            let wy = (cy as f64 + v) * cell;
            if rect_contains_closed(dom, wx, wy) {
                out.push(PointState {
                    wx,
                    wy,
                    wz: 0.0,
                    normal: [0.0, 0.0, 1.0],
                    slope_degrees: 0.0,
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [1.0, 1.0, 1.0],
                    origin_seed: node_seed,
                    cx,
                    cy,
                    k: 0,
                });
            }
        }
    }
    Ok(out)
}

/// Halo radius in meters required for exact R-round local priority MIS Poisson evaluation.
#[inline]
pub fn poisson_halo_m(min_distance_m: f64) -> f64 {
    let c = min_distance_m / libm::sqrt(2.0);
    (POISSON_ROUNDS as f64) * min_distance_m + 2.0 * c
}

/// Generates deterministic Poisson disk points using R-round local priority MIS dart-throwing.
///
/// Guarantees:
/// 1. Every surviving pair (including across chunk boundaries) satisfies `dist >= min_distance_m`.
/// 2. Finite spatial dependency radius `halo = R * min_distance_m + 2 * cell` makes region/chunk
///    evaluation strictly identical to the matching subset of global evaluation.
/// 3. Zero global RNG state, zero hash maps, zero thread-order dependence.
pub fn generate_poisson(
    node_seed: u64,
    min_distance_m: f64,
    surface_bounds: [f64; 4],
    eval_rect: [f64; 4],
) -> Result<Vec<PointState>> {
    if intersect_rect(surface_bounds, eval_rect).is_none() {
        return Ok(Vec::new());
    }
    let c = min_distance_m / libm::sqrt(2.0);
    let halo = poisson_halo_m(min_distance_m);
    let expanded_raw = [
        eval_rect[0] - halo,
        eval_rect[1] - halo,
        eval_rect[2] + halo,
        eval_rect[3] + halo,
    ];
    let Some(expanded) = intersect_rect(surface_bounds, expanded_raw) else {
        return Ok(Vec::new());
    };

    let cx0 = libm::floor(expanded[0] / c) as i64;
    let cx1 = libm::floor(expanded[2] / c) as i64;
    let cy0 = libm::floor(expanded[1] / c) as i64;
    let cy1 = libm::floor(expanded[3] / c) as i64;

    let nx_u64 = (cx1 as i128 - cx0 as i128 + 1).max(0) as u64;
    let ny_u64 = (cy1 as i128 - cy0 as i128 + 1).max(0) as u64;
    let n_cells_u64 = nx_u64.checked_mul(ny_u64).ok_or_else(|| {
        Error::new(
            Code::PcgInvalidParameter,
            "",
            "poisson cell grid overflows u64 (min_distance_m too small?)",
        )
    })?;
    if n_cells_u64 > MAX_POISSON_CELLS {
        return Err(Error::new(
            Code::PcgInstanceLimit,
            "",
            format!(
                "poisson grid requires {n_cells_u64} cells, exceeding safety limit {MAX_POISSON_CELLS}"
            ),
        ));
    }
    let nx = nx_u64 as usize;
    let ny = ny_u64 as usize;
    let n_cells = n_cells_u64 as usize;

    struct Cand {
        wx: f64,
        wy: f64,
        priority: u64,
        cx: i64,
        cy: i64,
        k: u32,
        bx: usize,
        by: usize,
        alive: bool,
        won: bool,
    }

    let mut head = vec![u32::MAX; n_cells];
    let mut next: Vec<u32> =
        Vec::with_capacity((n_cells * (POISSON_CANDIDATES_PER_CELL as usize)).min(65_536));
    let mut cands: Vec<Cand> =
        Vec::with_capacity((n_cells * (POISSON_CANDIDATES_PER_CELL as usize)).min(65_536));

    for by in 0..ny {
        let cy = cy0 + (by as i64);
        for bx in 0..nx {
            let cx = cx0 + (bx as i64);
            let cell_idx = by * nx + bx;
            for k in 0..POISSON_CANDIDATES_PER_CELL {
                let u = hash_point_f64(node_seed, cx, cy, k, 0);
                let v = hash_point_f64(node_seed, cx, cy, k, 1);
                let wx = (cx as f64 + u) * c;
                let wy = (cy as f64 + v) * c;
                if !rect_contains_closed(surface_bounds, wx, wy)
                    || !rect_contains_closed(expanded, wx, wy)
                {
                    continue;
                }
                let priority = hash_point_u64(node_seed, cx, cy, k, 2);
                let idx = cands.len() as u32;
                cands.push(Cand {
                    wx,
                    wy,
                    priority,
                    cx,
                    cy,
                    k,
                    bx,
                    by,
                    alive: true,
                    won: false,
                });
                next.push(head[cell_idx]);
                head[cell_idx] = idx;
            }
        }
    }

    let d_sq = min_distance_m * min_distance_m;
    let mut round_winners: Vec<u32> = Vec::new();
    let nx_i = nx as isize;
    let ny_i = ny as isize;

    for _round in 0..POISSON_ROUNDS {
        round_winners.clear();
        for i in 0..cands.len() {
            if !cands[i].alive {
                continue;
            }
            let pi = &cands[i];
            let p_key = (pi.priority, pi.cx, pi.cy, pi.k);
            let bx0 = (pi.bx as isize - 2).max(0) as usize;
            let bx1 = (pi.bx as isize + 2).min(nx_i - 1) as usize;
            let by0 = (pi.by as isize - 2).max(0) as usize;
            let by1 = (pi.by as isize + 2).min(ny_i - 1) as usize;

            let mut beaten = false;
            'nbr: for nby in by0..=by1 {
                let row = nby * nx;
                for nbx in bx0..=bx1 {
                    let mut j = head[row + nbx];
                    while j != u32::MAX {
                        let ju = j as usize;
                        if ju != i && cands[ju].alive {
                            let dx = pi.wx - cands[ju].wx;
                            let dy = pi.wy - cands[ju].wy;
                            if dx * dx + dy * dy < d_sq {
                                let q = &cands[ju];
                                let q_key = (q.priority, q.cx, q.cy, q.k);
                                if q_key > p_key {
                                    beaten = true;
                                    break 'nbr;
                                }
                            }
                        }
                        j = next[ju];
                    }
                }
            }
            if !beaten {
                round_winners.push(i as u32);
            }
        }

        if round_winners.is_empty() {
            break;
        }
        for &w in &round_winners {
            let wu = w as usize;
            cands[wu].won = true;
            cands[wu].alive = false;
        }
        for &w in &round_winners {
            let wu = w as usize;
            let wx = cands[wu].wx;
            let wy = cands[wu].wy;
            let wbx = cands[wu].bx as isize;
            let wby = cands[wu].by as isize;
            let bx0 = (wbx - 2).max(0) as usize;
            let bx1 = (wbx + 2).min(nx_i - 1) as usize;
            let by0 = (wby - 2).max(0) as usize;
            let by1 = (wby + 2).min(ny_i - 1) as usize;
            for nby in by0..=by1 {
                let row = nby * nx;
                for nbx in bx0..=bx1 {
                    let mut j = head[row + nbx];
                    while j != u32::MAX {
                        let ju = j as usize;
                        if cands[ju].alive {
                            let dx = wx - cands[ju].wx;
                            let dy = wy - cands[ju].wy;
                            if dx * dx + dy * dy < d_sq {
                                cands[ju].alive = false;
                            }
                        }
                        j = next[ju];
                    }
                }
            }
        }
    }

    let mut out = Vec::new();
    for cand in cands {
        if cand.won && rect_contains_closed(eval_rect, cand.wx, cand.wy) {
            out.push(PointState {
                wx: cand.wx,
                wy: cand.wy,
                wz: 0.0,
                normal: [0.0, 0.0, 1.0],
                slope_degrees: 0.0,
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0, 1.0, 1.0],
                origin_seed: node_seed,
                cx: cand.cx,
                cy: cand.cy,
                k: cand.k,
            });
        }
    }
    Ok(out)
}

/// Multiplies two quaternions `a * b` in `[x, y, z, w]` format.
#[inline]
pub fn quat_mul(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

/// Normalizes a quaternion; falls back to identity if degenerate.
#[inline]
pub fn quat_normalize(q: [f64; 4]) -> [f64; 4] {
    let len = libm::sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]);
    if len <= 1e-12 || !len.is_finite() {
        [0.0, 0.0, 0.0, 1.0]
    } else {
        let inv = 1.0 / len;
        [q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv]
    }
}

/// Builds a unit quaternion from a unit axis and angle in radians using `libm`.
#[inline]
pub fn quat_from_axis_angle(axis: [f64; 3], angle_rad: f64) -> [f64; 4] {
    let half = angle_rad * 0.5;
    let s = libm::sin(half);
    let c = libm::cos(half);
    quat_normalize([axis[0] * s, axis[1] * s, axis[2] * s, c])
}

/// Builds a unit quaternion rotating world `+Z` `[0, 0, 1]` toward blended upward `normal`.
pub fn quat_align_z_to_normal(normal: [f64; 3], strength: f64) -> [f64; 4] {
    let s = strength.clamp(0.0, 1.0);
    if s <= 0.0 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let tx = normal[0] * s;
    let ty = normal[1] * s;
    let tz = 1.0 + (normal[2] - 1.0) * s;
    let len = libm::sqrt(tx * tx + ty * ty + tz * tz);
    if len <= 1e-12 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let nx = tx / len;
    let ny = ty / len;
    let nz = tz / len;
    // cross([0,0,1], [nx,ny,nz]) = [-ny, nx, 0], dot = nz
    let w = 1.0 + nz;
    if w <= 1e-12 {
        return [1.0, 0.0, 0.0, 0.0];
    }
    quat_normalize([-ny, nx, 0.0, w])
}

/// Parameters for deterministic random point transforms.
#[derive(Debug, Clone, Copy)]
pub struct RandomTransformSpec {
    pub scale_min: f64,
    pub scale_max: f64,
    pub uniform_scale: bool,
    pub yaw_min_degrees: f64,
    pub yaw_max_degrees: f64,
    pub tilt_max_degrees: f64,
}

/// Applies deterministic scale, yaw, and tilt transforms to a point using pure hashes and `libm`.
pub fn apply_random_transform(pt: &mut PointState, node_seed: u64, spec: RandomTransformSpec) {
    let h_seed = pt.origin_seed ^ node_seed;
    if spec.uniform_scale {
        let t = hash_point_f64(h_seed, pt.cx, pt.cy, pt.k, 11);
        let s = spec.scale_min + (spec.scale_max - spec.scale_min) * t;
        pt.scale = [pt.scale[0] * s, pt.scale[1] * s, pt.scale[2] * s];
    } else {
        let sx = spec.scale_min
            + (spec.scale_max - spec.scale_min) * hash_point_f64(h_seed, pt.cx, pt.cy, pt.k, 11);
        let sy = spec.scale_min
            + (spec.scale_max - spec.scale_min) * hash_point_f64(h_seed, pt.cx, pt.cy, pt.k, 12);
        let sz = spec.scale_min
            + (spec.scale_max - spec.scale_min) * hash_point_f64(h_seed, pt.cx, pt.cy, pt.k, 13);
        pt.scale = [pt.scale[0] * sx, pt.scale[1] * sy, pt.scale[2] * sz];
    }

    let yaw_t = hash_point_f64(h_seed, pt.cx, pt.cy, pt.k, 14);
    let yaw_rad = (spec.yaw_min_degrees + (spec.yaw_max_degrees - spec.yaw_min_degrees) * yaw_t)
        * (PI / 180.0);
    let q_yaw = quat_from_axis_angle([0.0, 0.0, 1.0], yaw_rad);
    let mut q = quat_mul(pt.rotation, q_yaw);

    if spec.tilt_max_degrees > 0.0 {
        let tilt_angle =
            hash_point_f64(h_seed, pt.cx, pt.cy, pt.k, 15) * spec.tilt_max_degrees * (PI / 180.0);
        let axis_angle = hash_point_f64(h_seed, pt.cx, pt.cy, pt.k, 16) * TAU;
        let axis = [libm::cos(axis_angle), libm::sin(axis_angle), 0.0];
        let q_tilt = quat_from_axis_angle(axis, tilt_angle);
        q = quat_mul(q, q_tilt);
    }
    pt.rotation = quat_normalize(q);
}
