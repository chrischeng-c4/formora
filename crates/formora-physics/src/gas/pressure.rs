//! Deterministic Jacobi-preconditioned Conjugate Gradient (PCG) pressure Poisson projection
//! on a staggered MAC grid.
//!
//! Solves `A * x = b` where `x = (dt / rho) * p` and `b = -dx * div(u*)`.
//! Open domain faces impose Dirichlet `p = 0`; closed domain faces and solid obstacles impose
//! Neumann `dp/dn = 0`.
//!
//! All inner products and max-divergence reductions sum per Z-slice first and fold strictly
//! in ascending slice order `0..nz`, guaranteeing bit-identical results across thread counts.
use super::mac_grid::{MacGrid, parallel_slices, parallel_write_slices};
use formora_core::error::{Code, Error};
use formora_core::gas::{GasBoundaryKind, MAX_PRESSURE_DIVERGENCE};
use formora_core::operation::Result;

/// Projects `grid` velocities to be incompressible, returning `max |div u|` after projection.
pub fn project_pressure(
    grid: &mut MacGrid,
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
    let has_open_face =
        open_min_x || open_max_x || open_min_y || open_max_y || open_min_z || open_max_z;

    let solid = &grid.solid;
    let u = &grid.u;
    let v = &grid.v;
    let w = &grid.w;

    // Build RHS `b = -dx * div(u*)` and diagonal `diag` of the SPD/SPSD discrete Laplacian `A`.
    let mut b = vec![0.0_f64; cells];
    let mut diag = vec![0.0_f64; cells];
    let mut fluid_counts = vec![0usize; nz];

    // Compute per-slice b and diag.
    parallel_write_slices(&mut b, nz, stride, threads, |k, b_slice| {
        for j in 0..ny {
            for i in 0..nx {
                let c = i + nx * (j + ny * k);
                if solid[c] != 0 {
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

    parallel_write_slices(&mut diag, nz, stride, threads, |k, d_slice| {
        for j in 0..ny {
            for i in 0..nx {
                let c = i + nx * (j + ny * k);
                if solid[c] != 0 {
                    d_slice[i + nx * j] = 0.0;
                    continue;
                }
                let mut d = 0.0_f64;
                // -X
                if i > 0 {
                    if solid[c - 1] == 0 {
                        d += 1.0;
                    }
                } else if open_min_x {
                    d += 1.0;
                }
                // +X
                if i + 1 < nx {
                    if solid[c + 1] == 0 {
                        d += 1.0;
                    }
                } else if open_max_x {
                    d += 1.0;
                }
                // -Y
                if j > 0 {
                    if solid[c - nx] == 0 {
                        d += 1.0;
                    }
                } else if open_min_y {
                    d += 1.0;
                }
                // +Y
                if j + 1 < ny {
                    if solid[c + nx] == 0 {
                        d += 1.0;
                    }
                } else if open_max_y {
                    d += 1.0;
                }
                // -Z
                if k > 0 {
                    if solid[c - stride] == 0 {
                        d += 1.0;
                    }
                } else if open_min_z {
                    d += 1.0;
                }
                // +Z
                if k + 1 < nz {
                    if solid[c + stride] == 0 {
                        d += 1.0;
                    }
                } else if open_max_z {
                    d += 1.0;
                }
                d_slice[i + nx * j] = d;
            }
        }
    });

    // If completely closed domain (Neumann everywhere), remove tiny numerical mean divergence
    // so the singular system remains strictly compatible for PCG.
    if !has_open_face {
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
        for (k, (s, cnt)) in slice_stats.into_iter().enumerate() {
            total_sum += s;
            total_cnt += cnt;
            fluid_counts[k] = cnt;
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

    // Target residual scaled into `b` units: `max |div u| = max |r| / dx <= tol_div`.
    let target_div = tolerance.min(MAX_PRESSURE_DIVERGENCE * 0.5);
    let r_max_target = target_div * dx;

    // Warm-start with previous pressure (zeroing solid/isolated cells).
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

    // r = b - A * x
    let mut r = vec![0.0_f64; cells];
    let mut ap = vec![0.0_f64; cells];
    apply_laplacian(&x, &diag, solid, nx, ny, nz, threads, &mut ap);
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
        // z = M^-1 * r (Jacobi diagonal preconditioner)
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
            apply_laplacian(&p, &diag, solid, nx, ny, nz, threads, &mut ap);
            let p_ap = dot_deterministic(&p, &ap, nx, ny, nz, threads);
            if !p_ap.is_finite() || p_ap <= 1e-30 {
                break;
            }
            let alpha = rz / p_ap;
            if !alpha.is_finite() {
                return Err(unstable_err(frame, "non-finite PCG step length alpha"));
            }

            // Update x and r.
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

            // z = M^-1 * r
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

    // Subtract pressure gradient from faces adjacent to fluid cells.
    // Since `b = -dx * div(u*)` and `A x = b` (dimensionless stencil), `u_new = u* - (x_right - x_left)`.
    let u_stride = (nx + 1) * ny;
    parallel_write_slices(&mut grid.u, nz, u_stride, threads, |k, u_slice| {
        for j in 0..ny {
            for i in 0..=nx {
                if i == 0 {
                    if open_min_x && solid[nx * (j + ny * k)] == 0 {
                        let xr = x[nx * (j + ny * k)];
                        u_slice[i + (nx + 1) * j] -= xr;
                    }
                } else if i == nx {
                    if open_max_x && solid[(nx - 1) + nx * (j + ny * k)] == 0 {
                        let xl = x[(nx - 1) + nx * (j + ny * k)];
                        u_slice[i + (nx + 1) * j] += xl;
                    }
                } else {
                    let c_l = (i - 1) + nx * (j + ny * k);
                    let c_r = i + nx * (j + ny * k);
                    if solid[c_l] == 0 && solid[c_r] == 0 {
                        u_slice[i + (nx + 1) * j] -= x[c_r] - x[c_l];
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
                    if open_min_y && solid[i + nx * (ny * k)] == 0 {
                        let xf = x[i + nx * (ny * k)];
                        v_slice[i + nx * j] -= xf;
                    }
                } else if j == ny {
                    if open_max_y && solid[i + nx * ((ny - 1) + ny * k)] == 0 {
                        let xb = x[i + nx * ((ny - 1) + ny * k)];
                        v_slice[i + nx * j] += xb;
                    }
                } else {
                    let c_b = i + nx * ((j - 1) + ny * k);
                    let c_f = i + nx * (j + ny * k);
                    if solid[c_b] == 0 && solid[c_f] == 0 {
                        v_slice[i + nx * j] -= x[c_f] - x[c_b];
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
                    if open_min_z && solid[i + nx * j] == 0 {
                        let xt = x[i + nx * j];
                        w_slice[i + nx * j] -= xt;
                    }
                } else if k == nz {
                    if open_max_z && solid[i + nx * (j + ny * (nz - 1))] == 0 {
                        let xb = x[i + nx * (j + ny * (nz - 1))];
                        w_slice[i + nx * j] += xb;
                    }
                } else {
                    let c_b = i + nx * (j + ny * (k - 1));
                    let c_t = i + nx * (j + ny * k);
                    if solid[c_b] == 0 && solid[c_t] == 0 {
                        w_slice[i + nx * j] -= x[c_t] - x[c_b];
                    }
                }
            }
        }
    });

    grid.pressure = x;
    grid.enforce_boundaries();

    let max_div = grid.max_divergence(threads);
    if !max_div.is_finite() {
        return Err(unstable_err(
            frame,
            "non-finite divergence after pressure projection",
        ));
    }
    Ok(max_div)
}

#[allow(clippy::too_many_arguments)]
fn apply_laplacian(
    x: &[f64],
    diag: &[f64],
    solid: &[u8],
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
                if i > 0 && solid[c - 1] == 0 {
                    sum -= x[c - 1];
                }
                if i + 1 < nx && solid[c + 1] == 0 {
                    sum -= x[c + 1];
                }
                if j > 0 && solid[c - nx] == 0 {
                    sum -= x[c - nx];
                }
                if j + 1 < ny && solid[c + nx] == 0 {
                    sum -= x[c + nx];
                }
                if k > 0 && solid[c - stride] == 0 {
                    sum -= x[c - stride];
                }
                if k + 1 < nz && solid[c + stride] == 0 {
                    sum -= x[c + stride];
                }
                o_slice[i + nx * j] = sum;
            }
        }
    });
}

/// Deterministic dot product: per-Z-slice sum folded in ascending `k = 0..nz` order.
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

/// Deterministic max absolute value across all cells.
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
    .hint("reduce timestep (increase fps), lower buoyancy or inflow velocity, or increase max_pressure_iterations")
}
