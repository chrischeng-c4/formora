//! LSCM (Levy et al. 2002) and SLIM (Rabinovich et al. 2017) UV unwrapping solvers.
use super::islands::SeamIsland;
use super::math::{
    AREA_EPS, SparseSpd, local_tri_frame, mat2_mul, mat2_transpose, svd2_signed, tri_area_3d,
    tri_jacobian, tri_signed_area_2d,
};
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

const MAX_SLIM_ITERS: usize = 30;
const SLIM_TOL: f64 = 1e-10;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnwrapMethod {
    #[default]
    Lscm,
    Slim,
}

/// Unwraps one seam-cut island and scales its UVs so total UV area matches total 3D area.
pub fn unwrap_island(island: &SeamIsland, method: UnwrapMethod) -> Result<Vec<[f64; 2]>> {
    let nv = island.uv_positions.len();
    if nv < 2 || island.triangles.is_empty() {
        return Ok(vec![[0.0, 0.0]; nv]);
    }
    let mut uvs = solve_lscm(island)?;
    if method == UnwrapMethod::Slim {
        refine_slim(island, &mut uvs);
    }
    Ok(uvs)
}

fn pick_pins(island: &SeamIsland) -> (usize, usize) {
    let nv = island.uv_positions.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); nv];
    for &[a, b, c] in &island.triangles {
        adj[a].push(b);
        adj[b].push(a);
        adj[b].push(c);
        adj[c].push(b);
        adj[c].push(a);
        adj[a].push(c);
    }
    for list in &mut adj {
        list.sort_unstable();
        list.dedup();
    }

    let seed = island
        .boundary_vertices
        .iter()
        .position(|&b| b)
        .unwrap_or(0);
    let farthest = |start: usize| -> usize {
        let mut dist = vec![usize::MAX; nv];
        let mut queue = VecDeque::new();
        dist[start] = 0;
        queue.push_back(start);
        while let Some(u) = queue.pop_front() {
            for &w in &adj[u] {
                if dist[w] == usize::MAX {
                    dist[w] = dist[u] + 1;
                    queue.push_back(w);
                }
            }
        }
        let sp = island.uv_positions[start];
        let mut best = start;
        let mut best_key = (0usize, 0.0_f64);
        for (v, &dv) in dist.iter().enumerate() {
            if !island.boundary_vertices[v] || dv == usize::MAX {
                continue;
            }
            let vp = island.uv_positions[v];
            let dx = vp[0] - sp[0];
            let dy = vp[1] - sp[1];
            let dz = vp[2] - sp[2];
            let eucl = dx * dx + dy * dy + dz * dz;
            let key = (dv, eucl);
            if key.0 > best_key.0 || (key.0 == best_key.0 && key.1 > best_key.1) {
                best_key = key;
                best = v;
            }
        }
        best
    };

    let p0 = farthest(seed);
    let mut p1 = farthest(p0);
    if p0 == p1 {
        p1 = (0..nv).find(|&i| i != p0).unwrap_or(p0);
    }
    (p0, p1)
}

fn solve_lscm(island: &SeamIsland) -> Result<Vec<[f64; 2]>> {
    let nv = island.uv_positions.len();
    let (pin0, pin1) = pick_pins(island);

    let mut var_idx = vec![usize::MAX; nv];
    let mut n_free = 0usize;
    for (v, slot) in var_idx.iter_mut().enumerate() {
        if v != pin0 && v != pin1 {
            *slot = n_free;
            n_free += 1;
        }
    }

    let n_vars = 2 * n_free;
    let mut sys = SparseSpd::new(n_vars);

    let pin_val = |v: usize| -> Option<[f64; 2]> {
        if v == pin0 {
            Some([0.0, 0.0])
        } else if v == pin1 {
            Some([1.0, 0.0])
        } else {
            None
        }
    };

    let mut row1: Vec<(usize, f64)> = Vec::with_capacity(6);
    let mut row2: Vec<(usize, f64)> = Vec::with_capacity(6);
    let mut total_3d_area = 0.0;

    for &[i, j, k] in &island.triangles {
        let p0 = island.uv_positions[i];
        let p1 = island.uv_positions[j];
        let p2 = island.uv_positions[k];
        let Some((x1, x2, y2)) = local_tri_frame(p0, p1, p2) else {
            continue;
        };
        let area = 0.5 * x1 * y2;
        total_3d_area += area;
        let inv_scale = 1.0 / libm::sqrt(4.0 * area);

        let verts = [i, j, k];
        // Gradients scaled by 2 * area: gx = [-y2, y2, 0], gy = [x2 - x1, -x2, x1].
        let gx = [-y2 * inv_scale, y2 * inv_scale, 0.0];
        let gy = [(x2 - x1) * inv_scale, -x2 * inv_scale, x1 * inv_scale];

        // Row 1: du/dx - dv/dy = 0
        row1.clear();
        let mut rhs1 = 0.0;
        // Row 2: du/dy + dv/dx = 0
        row2.clear();
        let mut rhs2 = 0.0;

        for m in 0..3 {
            let v = verts[m];
            let cu = gx[m];
            let cv = gy[m];
            if let Some([pu, pv]) = pin_val(v) {
                rhs1 -= cu * pu - cv * pv;
                rhs2 -= cv * pu + cu * pv;
            } else {
                let ui = 2 * var_idx[v];
                let vi = ui + 1;
                if cu != 0.0 {
                    row1.push((ui, cu));
                    row2.push((vi, cu));
                }
                if cv != 0.0 {
                    row1.push((vi, -cv));
                    row2.push((ui, cv));
                }
            }
        }
        sys.add_least_squares_row(&row1, rhs1);
        sys.add_least_squares_row(&row2, rhs2);
    }

    let sol = if n_vars == 0 {
        Vec::new()
    } else {
        sys.solve().ok_or_else(|| {
            Error::new(
                Code::UvNeedsSeam,
                "/mesh",
                "LSCM linear system is singular for this island",
            )
            .hint("add seam edges to simplify the island topology")
        })?
    };

    let mut uvs = vec![[0.0, 0.0]; nv];
    for (v, uv) in uvs.iter_mut().enumerate() {
        if let Some(p) = pin_val(v) {
            *uv = p;
        } else {
            let idx = 2 * var_idx[v];
            *uv = [sol[idx], sol[idx + 1]];
        }
    }

    // Ensure positive overall UV orientation and normalize area to match 3D area.
    let mut signed_uv_area = 0.0;
    let mut abs_uv_area = 0.0;
    for &[i, j, k] in &island.triangles {
        let a = tri_signed_area_2d(uvs[i], uvs[j], uvs[k]);
        signed_uv_area += a;
        abs_uv_area += a.abs();
    }
    if signed_uv_area < 0.0 {
        for uv in &mut uvs {
            uv[0] = -uv[0];
        }
    }
    if total_3d_area > AREA_EPS && abs_uv_area > AREA_EPS {
        let s = libm::sqrt(total_3d_area / abs_uv_area);
        for uv in &mut uvs {
            uv[0] *= s;
            uv[1] *= s;
        }
    }
    Ok(uvs)
}

fn symmetric_dirichlet_energy(
    island: &SeamIsland,
    frames: &[Option<(f64, f64, f64)>],
    uvs: &[[f64; 2]],
) -> Option<f64> {
    let mut energy = 0.0;
    for (ti, &[i, j, k]) in island.triangles.iter().enumerate() {
        let Some((x1, x2, y2)) = frames[ti] else {
            continue;
        };
        let a3 = 0.5 * x1 * y2;
        let jac = tri_jacobian(x1, x2, y2, uvs[i], uvs[j], uvs[k]);
        let (_, [s1, s2], _) = svd2_signed(jac);
        if s2 <= 1e-12 || !s1.is_finite() || !s2.is_finite() {
            return None;
        }
        energy += a3 * (s1 * s1 + s2 * s2 + 1.0 / (s1 * s1) + 1.0 / (s2 * s2));
    }
    Some(energy)
}

fn refine_slim(island: &SeamIsland, uvs: &mut [[f64; 2]]) {
    let nv = island.uv_positions.len();
    if nv < 3 {
        return;
    }
    let frames: Vec<Option<(f64, f64, f64)>> = island
        .triangles
        .iter()
        .map(|&[i, j, k]| {
            local_tri_frame(
                island.uv_positions[i],
                island.uv_positions[j],
                island.uv_positions[k],
            )
        })
        .collect();

    // Only run SLIM if the LSCM initialization is strictly flip-free.
    let Some(mut cur_energy) = symmetric_dirichlet_energy(island, &frames, uvs) else {
        return;
    };

    let pin = 0usize;
    let n_free = nv - 1;
    let var_of = |v: usize| -> Option<usize> {
        match v.cmp(&pin) {
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Less => Some(v),
            std::cmp::Ordering::Greater => Some(v - 1),
        }
    };

    let mut row_terms: Vec<(usize, f64)> = Vec::with_capacity(6);
    for _ in 0..MAX_SLIM_ITERS {
        let mut sys = SparseSpd::new(2 * n_free);
        let pin_uv = uvs[pin];

        for (ti, &[i, j, k]) in island.triangles.iter().enumerate() {
            let Some((x1, x2, y2)) = frames[ti] else {
                continue;
            };
            let a3 = tri_area_3d(
                island.uv_positions[i],
                island.uv_positions[j],
                island.uv_positions[k],
            );
            let jac = tri_jacobian(x1, x2, y2, uvs[i], uvs[j], uvs[k]);
            let (u_mat, [s1, s2], v_mat) = svd2_signed(jac);
            if s2 <= 1e-12 {
                return;
            }
            // Exact symmetric Dirichlet proxy weights: w^2 = (s - s^-3) / (s - 1) = 1 + s^-1 + s^-2 + s^-3.
            let w1 = libm::sqrt(1.0 + 1.0 / s1 + 1.0 / (s1 * s1) + 1.0 / (s1 * s1 * s1));
            let w2 = libm::sqrt(1.0 + 1.0 / s2 + 1.0 / (s2 * s2) + 1.0 / (s2 * s2 * s2));
            let w_mat = mat2_mul(
                mat2_mul(u_mat, [[w1, 0.0], [0.0, w2]]),
                mat2_transpose(u_mat),
            );
            let r_mat = mat2_mul(u_mat, mat2_transpose(v_mat));
            let wr_mat = mat2_mul(w_mat, r_mat);

            let inv_2a = 1.0 / (x1 * y2);
            let gx = [-y2 * inv_2a, y2 * inv_2a, 0.0];
            let gy = [(x2 - x1) * inv_2a, -x2 * inv_2a, x1 * inv_2a];
            let sqrt_a = libm::sqrt(a3);
            let verts = [i, j, k];

            // Four scalar residuals: sqrt(a3) * (W * J - W * R)_{row, col} = 0.
            for row in 0..2 {
                for col in 0..2 {
                    row_terms.clear();
                    let mut rhs = sqrt_a * wr_mat[row][col];
                    for m in 0..3 {
                        let g = if col == 0 { gx[m] } else { gy[m] };
                        if g == 0.0 {
                            continue;
                        }
                        let v = verts[m];
                        let cu = sqrt_a * w_mat[row][0] * g;
                        let cv = sqrt_a * w_mat[row][1] * g;
                        if let Some(fi) = var_of(v) {
                            if cu != 0.0 {
                                row_terms.push((2 * fi, cu));
                            }
                            if cv != 0.0 {
                                row_terms.push((2 * fi + 1, cv));
                            }
                        } else {
                            rhs -= cu * pin_uv[0] + cv * pin_uv[1];
                        }
                    }
                    sys.add_least_squares_row(&row_terms, rhs);
                }
            }
        }

        let Some(sol) = sys.solve() else {
            break;
        };
        let mut target = vec![[0.0, 0.0]; nv];
        target[pin] = pin_uv;
        let mut max_step = 0.0_f64;
        for (v, tv) in target.iter_mut().enumerate() {
            if let Some(fi) = var_of(v) {
                *tv = [sol[2 * fi], sol[2 * fi + 1]];
                let step = libm::hypot(tv[0] - uvs[v][0], tv[1] - uvs[v][1]);
                max_step = max_step.max(step);
            }
        }
        if max_step < SLIM_TOL {
            break;
        }

        // Flip-preventing backtracking line search.
        let mut alpha = 1.0;
        let mut accepted = false;
        let mut candidate = vec![[0.0, 0.0]; nv];
        for _ in 0..24 {
            for v in 0..nv {
                candidate[v] = [
                    uvs[v][0] + alpha * (target[v][0] - uvs[v][0]),
                    uvs[v][1] + alpha * (target[v][1] - uvs[v][1]),
                ];
            }
            if let Some(e) = symmetric_dirichlet_energy(island, &frames, &candidate) {
                if e < cur_energy - 1e-12 {
                    uvs.copy_from_slice(&candidate);
                    cur_energy = e;
                    accepted = true;
                    break;
                }
            }
            alpha *= 0.5;
        }
        if !accepted {
            break;
        }
    }
}
