//! Deterministic free-surface Jacobi-PCG pressure Poisson projection on a staggered MAC grid.
//!
//! Uses a 3-state cell marker (`AIR = 0`, `FLUID = 1`, `SOLID = 2`).
//! - `FLUID` cells are active unknowns in `A x = b` where `x = (dt / rho) * p`, `b = -dx * div(u*)`.
//! - `AIR` cells and `open` domain faces impose Dirichlet `p = 0` (`x = 0`).
//! - `SOLID` cells and `closed` domain faces impose Neumann `dp/dn = 0` (zero flux).
//!
//! All inner products and residual norms sum per Z-slice first and fold strictly in ascending
//! slice order `0..nz`, guaranteeing bit-identical results across thread counts.
use crate::gas::mac_grid::{MacGrid, parallel_slices, parallel_write_slices};
use formora_core::error::{Code, Error};
use formora_core::gas::{GasBoundaryKind, MAX_PRESSURE_DIVERGENCE};
use formora_core::operation::Result;

pub const CELL_AIR: u8 = 0;
pub const CELL_FLUID: u8 = 1;
pub const CELL_SOLID: u8 = 2;

/// Computes maximum absolute discrete divergence across all `FLUID` cells (`1/s`).
pub fn max_fluid_divergence(grid: &MacGrid, cell_type: &[u8], threads: usize) -> f64 {
    let nx = grid.nx;
    let ny = grid.ny;
    let nz = grid.nz;
    let inv_dx = 1.0 / grid.dx;
    let u = &grid.u;
    let v = &grid.v;
    let w = &grid.w;

    let slice_max: Vec<f64> = parallel_slices(nz, threads, |k| {
        let mut m = 0.0_f64;
        for j in 0..ny {
            for i in 0..nx {
                let c = i + nx * (j + ny * k);
                if cell_type[c] != CELL_FLUID {
                    continue;
                }
                let u_lo = u[i + (nx + 1) * (j + ny * k)];
                let u_hi = u[i + 1 + (nx + 1) * (j + ny * k)];
                let v_lo = v[i + nx * (j + (ny + 1) * k)];
                let v_hi = v[i + nx * (j + 1 + (ny + 1) * k)];
                let w_lo = w[i + nx * (j + ny * k)];
                let w_hi = w[i + nx * (j + ny * (k + 1))];
                let div = ((u_hi - u_lo) + (v_hi - v_lo) + (w_hi - w_lo)) * inv_dx;
                let a = div.abs();
                if !a.is_finite() {
                    return f64::NAN;
                }
                if a > m {
                    m = a;
                }
            }
        }
        m
    });

    let mut max_div = 0.0_f64;
    for s in slice_max {
        if !s.is_finite() {
            return f64::NAN;
        }
        if s > max_div {
            max_div = s;
        }
    }
    max_div
}

/// Solves free-surface incompressible pressure projection on `grid`, returning `max |div u|`
/// across all `FLUID` cells after projection (`1/s`).
pub fn project_free_surface(
    grid: &mut MacGrid,
    cell_type: &[u8],
    tolerance: f64,
    max_iterations: u32,
    threads: usize,
    frame: u32,
) -> Result<f64> {
    grid.enforce_boundaries();

    let nx = grid.nx;
    let ny = grid.ny;
    let nz = grid.nz;
    let dx = grid.dx;
    let stride = nx * ny;
    let cells = stride * nz;
    let bounds = grid.boundaries;

    let open_min_x = bounds.min_x == GasBoundaryKind::Open;
    let open_max_x = bounds.max_x == GasBoundaryKind::Open;
    let open_min_y = bounds.min_y == GasBoundaryKind::Open;
    let open_max_y = bounds.max_y == GasBoundaryKind::Open;
    let open_min_z = bounds.min_z == GasBoundaryKind::Open;
    let open_max_z = bounds.max_z == GasBoundaryKind::Open;

    let u = &grid.u;
    let v = &grid.v;
    let w = &grid.w;

    // Build RHS `b = -dx * div(u*)` and Laplacian diagonal `diag` for FLUID cells.
    let mut b = vec![0.0_f64; cells];
    let mut diag = vec![0.0_f64; cells];

    parallel_write_slices(&mut b, nz, stride, threads, |k, b_slice| {
        for j in 0..ny {
            for i in 0..nx {
                let c = i + nx * (j + ny * k);
                if cell_type[c] != CELL_FLUID {
                    b_slice[i + nx * j] = 0.0;
                    continue;
                }
                let u_lo = u[i + (nx + 1) * (j + ny * k)];
                let u_hi = u[i + 1 + (nx + 1) * (j + ny * k)];
                let v_lo = v[i + nx * (j + (ny + 1) * k)];
                let v_hi = v[i + nx * (j + 1 + (ny + 1) * k)];
                let w_lo = w[i + nx * (j + ny * k)];
                let w_hi = w[i + nx * (j + ny * (k + 1))];
                b_slice[i + nx * j] = -((u_hi - u_lo) + (v_hi - v_lo) + (w_hi - w_lo));
            }
        }
    });

    let slice_flags: Vec<(usize, bool)> = parallel_slices(nz, threads, |k| {
        let mut fluid_cnt = 0usize;
        let mut touches_dirichlet = false;
        for j in 0..ny {
            for i in 0..nx {
                let c = i + nx * (j + ny * k);
                if cell_type[c] != CELL_FLUID {
                    continue;
                }
                fluid_cnt += 1;
                if i > 0 {
                    if cell_type[c - 1] == CELL_AIR {
                        touches_dirichlet = true;
                    }
                } else if open_min_x {
                    touches_dirichlet = true;
                }
                if i + 1 < nx {
                    if cell_type[c + 1] == CELL_AIR {
                        touches_dirichlet = true;
                    }
                } else if open_max_x {
                    touches_dirichlet = true;
                }
                if j > 0 {
                    if cell_type[c - nx] == CELL_AIR {
                        touches_dirichlet = true;
                    }
                } else if open_min_y {
                    touches_dirichlet = true;
                }
                if j + 1 < ny {
                    if cell_type[c + nx] == CELL_AIR {
                        touches_dirichlet = true;
                    }
                } else if open_max_y {
                    touches_dirichlet = true;
                }
                if k > 0 {
                    if cell_type[c - stride] == CELL_AIR {
                        touches_dirichlet = true;
                    }
                } else if open_min_z {
                    touches_dirichlet = true;
                }
                if k + 1 < nz {
                    if cell_type[c + stride] == CELL_AIR {
                        touches_dirichlet = true;
                    }
                } else if open_max_z {
                    touches_dirichlet = true;
                }
            }
        }
        (fluid_cnt, touches_dirichlet)
    });

    let mut total_fluid = 0usize;
    let mut has_dirichlet = false;
    for (cnt, td) in slice_flags {
        total_fluid += cnt;
        has_dirichlet |= td;
    }
    if total_fluid == 0 {
        grid.pressure.fill(0.0);
        return Ok(0.0);
    }

    parallel_write_slices(&mut diag, nz, stride, threads, |k, d_slice| {
        for j in 0..ny {
            for i in 0..nx {
                let c = i + nx * (j + ny * k);
                if cell_type[c] != CELL_FLUID {
                    d_slice[i + nx * j] = 0.0;
                    continue;
                }
                let mut d = 0.0_f64;
                // -X
                if i > 0 {
                    if cell_type[c - 1] != CELL_SOLID {
                        d += 1.0;
                    }
                } else if open_min_x {
                    d += 1.0;
                }
                // +X
                if i + 1 < nx {
                    if cell_type[c + 1] != CELL_SOLID {
                        d += 1.0;
                    }
                } else if open_max_x {
                    d += 1.0;
                }
                // -Y
                if j > 0 {
                    if cell_type[c - nx] != CELL_SOLID {
                        d += 1.0;
                    }
                } else if open_min_y {
                    d += 1.0;
                }
                // +Y
                if j + 1 < ny {
                    if cell_type[c + nx] != CELL_SOLID {
                        d += 1.0;
                    }
                } else if open_max_y {
                    d += 1.0;
                }
                // -Z
                if k > 0 {
                    if cell_type[c - stride] != CELL_SOLID {
                        d += 1.0;
                    }
                } else if open_min_z {
                    d += 1.0;
                }
                // +Z
                if k + 1 < nz {
                    if cell_type[c + stride] != CELL_SOLID {
                        d += 1.0;
                    }
                } else if open_max_z {
                    d += 1.0;
                }
                d_slice[i + nx * j] = d;
            }
        }
    });

    // Pure-Neumann fallback: remove mean divergence so the singular system stays compatible.
    if !has_dirichlet {
        let slice_stats: Vec<(f64, usize)> = parallel_slices(nz, threads, |k| {
            let mut sum = 0.0_f64;
            let mut cnt = 0usize;
            for j in 0..ny {
                for i in 0..nx {
                    let c = i + nx * (j + ny * k);
                    if diag[c] > 0.0 {
                        sum += b[c];
                        cnt += 1;
                    }
                }
            }
            (sum, cnt)
        });
        let mut total_sum = 0.0_f64;
        let mut total_cnt = 0usize;
        for (s, cnt) in slice_stats {
            total_sum += s;
            total_cnt += cnt;
        }
        if total_cnt > 0 {
            let mean = total_sum / (total_cnt as f64);
            parallel_write_slices(&mut b, nz, stride, threads, |k, b_slice| {
                for j in 0..ny {
                    for i in 0..nx {
                        let c = i + nx * (j + ny * k);
                        if diag[c] > 0.0 {
                            b_slice[i + nx * j] -= mean;
                        } else {
                            b_slice[i + nx * j] = 0.0;
                        }
                    }
                }
            });
        }
    }

    let target_div = tolerance.min(MAX_PRESSURE_DIVERGENCE * 0.5);
    let r_max_target = target_div * dx;

    let mut x = std::mem::take(&mut grid.pressure);
    if x.len() != cells {
        x.resize(cells, 0.0);
    }
    parallel_write_slices(&mut x, nz, stride, threads, |k, x_slice| {
        for j in 0..ny {
            for i in 0..nx {
                let c = i + nx * (j + ny * k);
                if diag[c] <= 0.0 || !x_slice[i + nx * j].is_finite() {
                    x_slice[i + nx * j] = 0.0;
                }
            }
        }
    });

    let mut r = vec![0.0_f64; cells];
    let mut ap = vec![0.0_f64; cells];
    apply_fluid_laplacian(&x, &diag, cell_type, nx, ny, nz, threads, &mut ap);
    parallel_write_slices(&mut r, nz, stride, threads, |k, r_slice| {
        let base = k * stride;
        for (local, slot) in r_slice.iter_mut().enumerate().take(stride) {
            let c = base + local;
            *slot = if diag[c] > 0.0 { b[c] - ap[c] } else { 0.0 };
        }
    });

    let init_rmax = max_abs_deterministic(&r, nx, ny, nz, threads);
    if !init_rmax.is_finite() {
        return Err(unstable_err(
            frame,
            "non-finite initial divergence before pressure projection",
        ));
    }

    if init_rmax > r_max_target {
        let mut z = vec![0.0_f64; cells];
        parallel_write_slices(&mut z, nz, stride, threads, |k, z_slice| {
            let base = k * stride;
            for (local, slot) in z_slice.iter_mut().enumerate().take(stride) {
                let c = base + local;
                let d = diag[c];
                *slot = if d > 0.0 { r[c] / d } else { 0.0 };
            }
        });
        let mut p = z.clone();
        let mut rz = dot_deterministic(&r, &z, nx, ny, nz, threads);

        let hard_cap = max_iterations.max(200);
        for _iter in 0..hard_cap {
            if !rz.is_finite() || rz <= 0.0 {
                break;
            }
            apply_fluid_laplacian(&p, &diag, cell_type, nx, ny, nz, threads, &mut ap);
            let p_ap = dot_deterministic(&p, &ap, nx, ny, nz, threads);
            if !p_ap.is_finite() || p_ap <= 1e-30 {
                break;
            }
            let alpha = rz / p_ap;
            if !alpha.is_finite() {
                return Err(unstable_err(frame, "non-finite PCG step length alpha"));
            }

            parallel_write_slices(&mut x, nz, stride, threads, |k, x_slice| {
                let base = k * stride;
                for (local, slot) in x_slice.iter_mut().enumerate().take(stride) {
                    let c = base + local;
                    if diag[c] > 0.0 {
                        *slot += alpha * p[c];
                    }
                }
            });
            parallel_write_slices(&mut r, nz, stride, threads, |k, r_slice| {
                let base = k * stride;
                for (local, slot) in r_slice.iter_mut().enumerate().take(stride) {
                    let c = base + local;
                    if diag[c] > 0.0 {
                        *slot -= alpha * ap[c];
                    }
                }
            });

            let rmax = max_abs_deterministic(&r, nx, ny, nz, threads);
            if !rmax.is_finite() {
                return Err(unstable_err(frame, "non-finite residual during PCG solve"));
            }
            if rmax <= r_max_target {
                break;
            }

            parallel_write_slices(&mut z, nz, stride, threads, |k, z_slice| {
                let base = k * stride;
                for (local, slot) in z_slice.iter_mut().enumerate().take(stride) {
                    let c = base + local;
                    let d = diag[c];
                    *slot = if d > 0.0 { r[c] / d } else { 0.0 };
                }
            });
            let rz_new = dot_deterministic(&r, &z, nx, ny, nz, threads);
            let beta = rz_new / rz;
            if !beta.is_finite() {
                return Err(unstable_err(frame, "non-finite PCG update factor beta"));
            }
            parallel_write_slices(&mut p, nz, stride, threads, |k, p_slice| {
                let base = k * stride;
                for (local, slot) in p_slice.iter_mut().enumerate().take(stride) {
                    let c = base + local;
                    *slot = if diag[c] > 0.0 {
                        z[c] + beta * *slot
                    } else {
                        0.0
                    };
                }
            });
            rz = rz_new;
        }
    }

    // Subtract pressure gradient on EVERY non-solid face adjacent to at least one FLUID cell.
    // AIR cells and open domain faces have `x = 0` (Dirichlet free surface).
    let u_stride = (nx + 1) * ny;
    parallel_write_slices(&mut grid.u, nz, u_stride, threads, |k, u_slice| {
        for j in 0..ny {
            for i in 0..=nx {
                if i == 0 {
                    if open_min_x && cell_type[nx * (j + ny * k)] == CELL_FLUID {
                        u_slice[i + (nx + 1) * j] -= x[nx * (j + ny * k)];
                    }
                } else if i == nx {
                    if open_max_x && cell_type[(nx - 1) + nx * (j + ny * k)] == CELL_FLUID {
                        u_slice[i + (nx + 1) * j] += x[(nx - 1) + nx * (j + ny * k)];
                    }
                } else {
                    let c_l = (i - 1) + nx * (j + ny * k);
                    let c_r = i + nx * (j + ny * k);
                    let tl = cell_type[c_l];
                    let tr = cell_type[c_r];
                    if (tl == CELL_FLUID || tr == CELL_FLUID)
                        && tl != CELL_SOLID
                        && tr != CELL_SOLID
                    {
                        let xl = if tl == CELL_FLUID { x[c_l] } else { 0.0 };
                        let xr = if tr == CELL_FLUID { x[c_r] } else { 0.0 };
                        u_slice[i + (nx + 1) * j] -= xr - xl;
                    }
                }
            }
        }
    });

    let v_stride = nx * (ny + 1);
    parallel_write_slices(&mut grid.v, nz, v_stride, threads, |k, v_slice| {
        for j in 0..=ny {
            for i in 0..nx {
                if j == 0 {
                    if open_min_y && cell_type[i + nx * (ny * k)] == CELL_FLUID {
                        v_slice[i + nx * j] -= x[i + nx * (ny * k)];
                    }
                } else if j == ny {
                    if open_max_y && cell_type[i + nx * ((ny - 1) + ny * k)] == CELL_FLUID {
                        v_slice[i + nx * j] += x[i + nx * ((ny - 1) + ny * k)];
                    }
                } else {
                    let c_b = i + nx * ((j - 1) + ny * k);
                    let c_f = i + nx * (j + ny * k);
                    let tb = cell_type[c_b];
                    let tf = cell_type[c_f];
                    if (tb == CELL_FLUID || tf == CELL_FLUID)
                        && tb != CELL_SOLID
                        && tf != CELL_SOLID
                    {
                        let xb = if tb == CELL_FLUID { x[c_b] } else { 0.0 };
                        let xf = if tf == CELL_FLUID { x[c_f] } else { 0.0 };
                        v_slice[i + nx * j] -= xf - xb;
                    }
                }
            }
        }
    });

    let w_stride = nx * ny;
    parallel_write_slices(&mut grid.w, nz + 1, w_stride, threads, |k, w_slice| {
        for j in 0..ny {
            for i in 0..nx {
                if k == 0 {
                    if open_min_z && cell_type[i + nx * j] == CELL_FLUID {
                        w_slice[i + nx * j] -= x[i + nx * j];
                    }
                } else if k == nz {
                    if open_max_z && cell_type[i + nx * (j + ny * (nz - 1))] == CELL_FLUID {
                        w_slice[i + nx * j] += x[i + nx * (j + ny * (nz - 1))];
                    }
                } else {
                    let c_b = i + nx * (j + ny * (k - 1));
                    let c_t = i + nx * (j + ny * k);
                    let tb = cell_type[c_b];
                    let tt = cell_type[c_t];
                    if (tb == CELL_FLUID || tt == CELL_FLUID)
                        && tb != CELL_SOLID
                        && tt != CELL_SOLID
                    {
                        let xb = if tb == CELL_FLUID { x[c_b] } else { 0.0 };
                        let xt = if tt == CELL_FLUID { x[c_t] } else { 0.0 };
                        w_slice[i + nx * j] -= xt - xb;
                    }
                }
            }
        }
    });

    grid.pressure = x;
    grid.enforce_boundaries();

    let max_div = max_fluid_divergence(grid, cell_type, threads);
    if !max_div.is_finite() {
        return Err(unstable_err(
            frame,
            "non-finite divergence after pressure projection",
        ));
    }
    if max_div >= MAX_PRESSURE_DIVERGENCE {
        return Err(unstable_err(
            frame,
            &format!(
                "pressure solver failed to converge: max_divergence={max_div:.6} >= {MAX_PRESSURE_DIVERGENCE}"
            ),
        ));
    }
    Ok(max_div)
}

#[allow(clippy::too_many_arguments)]
fn apply_fluid_laplacian(
    x: &[f64],
    diag: &[f64],
    cell_type: &[u8],
    nx: usize,
    ny: usize,
    nz: usize,
    threads: usize,
    out: &mut [f64],
) {
    let stride = nx * ny;
    parallel_write_slices(out, nz, stride, threads, |k, o_slice| {
        for j in 0..ny {
            for i in 0..nx {
                let c = i + nx * (j + ny * k);
                let d = diag[c];
                if d <= 0.0 {
                    o_slice[i + nx * j] = 0.0;
                    continue;
                }
                let mut sum = d * x[c];
                if i > 0 && cell_type[c - 1] == CELL_FLUID {
                    sum -= x[c - 1];
                }
                if i + 1 < nx && cell_type[c + 1] == CELL_FLUID {
                    sum -= x[c + 1];
                }
                if j > 0 && cell_type[c - nx] == CELL_FLUID {
                    sum -= x[c - nx];
                }
                if j + 1 < ny && cell_type[c + nx] == CELL_FLUID {
                    sum -= x[c + nx];
                }
                if k > 0 && cell_type[c - stride] == CELL_FLUID {
                    sum -= x[c - stride];
                }
                if k + 1 < nz && cell_type[c + stride] == CELL_FLUID {
                    sum -= x[c + stride];
                }
                o_slice[i + nx * j] = sum;
            }
        }
    });
}

fn dot_deterministic(a: &[f64], b: &[f64], nx: usize, ny: usize, nz: usize, threads: usize) -> f64 {
    let stride = nx * ny;
    let slice_sums: Vec<f64> = parallel_slices(nz, threads, |k| {
        let base = k * stride;
        let mut s = 0.0_f64;
        for local in 0..stride {
            s += a[base + local] * b[base + local];
        }
        s
    });
    let mut total = 0.0_f64;
    for s in slice_sums {
        total += s;
    }
    total
}

fn max_abs_deterministic(a: &[f64], nx: usize, ny: usize, nz: usize, threads: usize) -> f64 {
    let stride = nx * ny;
    let slice_max: Vec<f64> = parallel_slices(nz, threads, |k| {
        let base = k * stride;
        let mut m = 0.0_f64;
        for local in 0..stride {
            let v = a[base + local].abs();
            if !v.is_finite() {
                return f64::NAN;
            }
            if v > m {
                m = v;
            }
        }
        m
    });
    let mut max_v = 0.0_f64;
    for s in slice_max {
        if !s.is_finite() {
            return f64::NAN;
        }
        if s > max_v {
            max_v = s;
        }
    }
    max_v
}

fn unstable_err(frame: u32, reason: &str) -> Error {
    Error::new(
        Code::FluidUnstable,
        format!("/frame/{frame}"),
        format!("fluid solver became unstable at frame {frame}: {reason}"),
    )
    .hint("reduce timestep (increase fps), lower particle velocities, or increase max_pressure_iterations")
}
