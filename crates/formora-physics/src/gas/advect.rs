//! Clamped MacCormack (BFECC) advection with RK2 midpoint backtracing.
//! Guarantees non-negativity for density/fuel/flame and deterministic thread-independent output.
use super::mac_grid::{
    parallel_write_slices, sample_trilinear_minmax, sample_velocity_at_cell_coords,
};

#[inline]
#[allow(clippy::too_many_arguments)]
fn backtrace_rk2(
    u: &[f64],
    v: &[f64],
    w: &[f64],
    nx: usize,
    ny: usize,
    nz: usize,
    px: f64,
    py: f64,
    pz: f64,
    dt_over_dx: f64,
) -> [f64; 3] {
    let v0 = sample_velocity_at_cell_coords(u, v, w, nx, ny, nz, px, py, pz);
    let mx = px - 0.5 * dt_over_dx * v0[0];
    let my = py - 0.5 * dt_over_dx * v0[1];
    let mz = pz - 0.5 * dt_over_dx * v0[2];
    let vm = sample_velocity_at_cell_coords(u, v, w, nx, ny, nz, mx, my, mz);
    [
        px - dt_over_dx * vm[0],
        py - dt_over_dx * vm[1],
        pz - dt_over_dx * vm[2],
    ]
}

/// Advects a cell-centered scalar field using clamped MacCormack advection.
/// If `clamp_non_negative` is true, output values are strictly `>= 0.0`.
/// Solid cells keep `solid_value`.
#[allow(clippy::too_many_arguments)]
pub fn advect_scalar_maccormack(
    src: &[f64],
    solid: &[u8],
    u: &[f64],
    v: &[f64],
    w: &[f64],
    nx: usize,
    ny: usize,
    nz: usize,
    dx: f64,
    dt: f64,
    clamp_non_negative: bool,
    solid_value: f64,
    threads: usize,
) -> Vec<f64> {
    let stride = nx * ny;
    let total = stride * nz;
    let dt_over_dx = dt / dx;

    // Pass 1: forward semi-Lagrangian estimate phi_hat.
    let mut phi_hat = vec![0.0_f64; total];
    parallel_write_slices(&mut phi_hat, nz, stride, threads, |k, out_slice| {
        for j in 0..ny {
            for i in 0..nx {
                let c = i + nx * (j + ny * k);
                if solid[c] != 0 {
                    out_slice[i + nx * j] = solid_value;
                    continue;
                }
                let px = i as f64 + 0.5;
                let py = j as f64 + 0.5;
                let pz = k as f64 + 0.5;
                let back = backtrace_rk2(u, v, w, nx, ny, nz, px, py, pz, dt_over_dx);
                let (val, _, _) = sample_trilinear_minmax(
                    src,
                    nx,
                    ny,
                    nz,
                    back[0] - 0.5,
                    back[1] - 0.5,
                    back[2] - 0.5,
                );
                out_slice[i + nx * j] = val;
            }
        }
    });

    // Pass 2: backward semi-Lagrangian estimate + clamped MacCormack correction.
    let mut dst = vec![0.0_f64; total];
    parallel_write_slices(&mut dst, nz, stride, threads, |k, out_slice| {
        for j in 0..ny {
            for i in 0..nx {
                let c = i + nx * (j + ny * k);
                if solid[c] != 0 {
                    out_slice[i + nx * j] = solid_value;
                    continue;
                }
                let px = i as f64 + 0.5;
                let py = j as f64 + 0.5;
                let pz = k as f64 + 0.5;

                // Forward trace from current cell (using -dt_over_dx) to measure error.
                let fwd = backtrace_rk2(u, v, w, nx, ny, nz, px, py, pz, -dt_over_dx);
                let (phi_back, _, _) = sample_trilinear_minmax(
                    &phi_hat,
                    nx,
                    ny,
                    nz,
                    fwd[0] - 0.5,
                    fwd[1] - 0.5,
                    fwd[2] - 0.5,
                );

                // Backward trace for local clamping bounds.
                let back = backtrace_rk2(u, v, w, nx, ny, nz, px, py, pz, dt_over_dx);
                let (val_sl, min_v, max_v) = sample_trilinear_minmax(
                    src,
                    nx,
                    ny,
                    nz,
                    back[0] - 0.5,
                    back[1] - 0.5,
                    back[2] - 0.5,
                );

                // Revert to monotone SL if backtraced sample touches a solid boundary cell
                // so mass doesn't oscillate near walls.
                let bi = (libm::floor(back[0]) as isize).clamp(0, nx as isize - 1) as usize;
                let bj = (libm::floor(back[1]) as isize).clamp(0, ny as isize - 1) as usize;
                let bk = (libm::floor(back[2]) as isize).clamp(0, nz as isize - 1) as usize;
                let near_solid = solid[bi + nx * (bj + ny * bk)] != 0;

                let corrected = if near_solid {
                    val_sl
                } else {
                    let cand = phi_hat[c] + 0.5 * (src[c] - phi_back);
                    if cand < min_v || cand > max_v || !cand.is_finite() {
                        val_sl
                    } else {
                        cand
                    }
                };
                out_slice[i + nx * j] = if clamp_non_negative {
                    corrected.max(0.0)
                } else {
                    corrected
                };
            }
        }
    });

    dst
}

/// Advects staggered MAC velocities `(u, v, w)` with RK2 semi-Lagrangian + clamped MacCormack.
#[allow(clippy::too_many_arguments)]
pub fn advect_velocity_maccormack(
    u: &[f64],
    v: &[f64],
    w: &[f64],
    nx: usize,
    ny: usize,
    nz: usize,
    dx: f64,
    dt: f64,
    threads: usize,
) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
    let dt_over_dx = dt / dx;

    let new_u = advect_face_component(
        u,
        nx + 1,
        ny,
        nz,
        0.0,
        0.5,
        0.5,
        u,
        v,
        w,
        nx,
        ny,
        nz,
        dt_over_dx,
        threads,
    );
    let new_v = advect_face_component(
        v,
        nx,
        ny + 1,
        nz,
        0.5,
        0.0,
        0.5,
        u,
        v,
        w,
        nx,
        ny,
        nz,
        dt_over_dx,
        threads,
    );
    let new_w = advect_face_component(
        w,
        nx,
        ny,
        nz + 1,
        0.5,
        0.5,
        0.0,
        u,
        v,
        w,
        nx,
        ny,
        nz,
        dt_over_dx,
        threads,
    );
    (new_u, new_v, new_w)
}

#[allow(clippy::too_many_arguments)]
fn advect_face_component(
    src: &[f64],
    sx: usize,
    sy: usize,
    sz: usize,
    off_x: f64,
    off_y: f64,
    off_z: f64,
    u: &[f64],
    v: &[f64],
    w: &[f64],
    nx: usize,
    ny: usize,
    nz: usize,
    dt_over_dx: f64,
    threads: usize,
) -> Vec<f64> {
    let stride = sx * sy;
    let total = stride * sz;
    let mut hat = vec![0.0_f64; total];

    parallel_write_slices(&mut hat, sz, stride, threads, |k, out_slice| {
        for j in 0..sy {
            for i in 0..sx {
                let px = i as f64 + off_x;
                let py = j as f64 + off_y;
                let pz = k as f64 + off_z;
                let back = backtrace_rk2(u, v, w, nx, ny, nz, px, py, pz, dt_over_dx);
                let (val, _, _) = sample_trilinear_minmax(
                    src,
                    sx,
                    sy,
                    sz,
                    back[0] - off_x,
                    back[1] - off_y,
                    back[2] - off_z,
                );
                out_slice[i + sx * j] = val;
            }
        }
    });

    let mut dst = vec![0.0_f64; total];
    parallel_write_slices(&mut dst, sz, stride, threads, |k, out_slice| {
        for j in 0..sy {
            for i in 0..sx {
                let idx = i + sx * (j + sy * k);
                let px = i as f64 + off_x;
                let py = j as f64 + off_y;
                let pz = k as f64 + off_z;
                let fwd = backtrace_rk2(u, v, w, nx, ny, nz, px, py, pz, -dt_over_dx);
                let (val_back, _, _) = sample_trilinear_minmax(
                    &hat,
                    sx,
                    sy,
                    sz,
                    fwd[0] - off_x,
                    fwd[1] - off_y,
                    fwd[2] - off_z,
                );
                let back = backtrace_rk2(u, v, w, nx, ny, nz, px, py, pz, dt_over_dx);
                let (val_sl, min_v, max_v) = sample_trilinear_minmax(
                    src,
                    sx,
                    sy,
                    sz,
                    back[0] - off_x,
                    back[1] - off_y,
                    back[2] - off_z,
                );
                let cand = hat[idx] + 0.5 * (src[idx] - val_back);
                out_slice[i + sx * j] = if cand < min_v || cand > max_v || !cand.is_finite() {
                    val_sl
                } else {
                    cand
                };
            }
        }
    });

    dst
}
