//! Closed-boundary deterministic thermal and hydraulic droplet erosion.
//! See `docs/terrain.md`.
use crate::noise::Rng;
use core::f64::consts::{PI, SQRT_2, TAU};

/// Summary returned by an erosion run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ErosionStats {
    pub iterations_run: u32,
    pub droplets_run: u64,
    pub unsettled_sediment: f64,
    pub max_slope_degrees: f64,
}

/// Parameters for hydraulic droplet erosion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HydraulicParams {
    pub droplets: u64,
    pub seed: u64,
    pub inertia: f64,
    pub sediment_capacity: f64,
    pub erode_speed: f64,
    pub deposit_speed: f64,
    pub evaporate_speed: f64,
    pub gravity: f64,
    pub max_steps: u32,
}

impl Default for HydraulicParams {
    fn default() -> Self {
        Self {
            droplets: 50_000,
            seed: 0,
            inertia: 0.05,
            sediment_capacity: 4.0,
            erode_speed: 0.3,
            deposit_speed: 0.3,
            evaporate_speed: 0.01,
            gravity: 4.0,
            max_steps: 64,
        }
    }
}

const NEIGHBORS_8: [(isize, isize, f64); 8] = [
    (-1, 0, 1.0),
    (1, 0, 1.0),
    (0, -1, 1.0),
    (0, 1, 1.0),
    (-1, -1, SQRT_2),
    (1, -1, SQRT_2),
    (-1, 1, SQRT_2),
    (1, 1, SQRT_2),
];

/// Computes the maximum slope in degrees across all 8-neighbor pairs (matching the thermal talus angle criterion).
pub fn max_slope_degrees(grid: &[f64], n: usize, spacing_m: f64) -> f64 {
    if n < 2 {
        return 0.0;
    }
    let mut max_grad = 0.0_f64;
    for y in 0..n {
        for x in 0..n {
            let h = grid[y * n + x];
            if x + 1 < n {
                let gx = (grid[y * n + x + 1] - h).abs() / spacing_m;
                if gx > max_grad {
                    max_grad = gx;
                }
            }
            if y + 1 < n {
                let gy = (grid[(y + 1) * n + x] - h).abs() / spacing_m;
                if gy > max_grad {
                    max_grad = gy;
                }
            }
            if x + 1 < n && y + 1 < n {
                let h10 = grid[y * n + x + 1];
                let h01 = grid[(y + 1) * n + x];
                let h11 = grid[(y + 1) * n + x + 1];
                let gd1 = (h11 - h).abs() / (spacing_m * SQRT_2);
                let gd2 = (h10 - h01).abs() / (spacing_m * SQRT_2);
                if gd1 > max_grad {
                    max_grad = gd1;
                }
                if gd2 > max_grad {
                    max_grad = gd2;
                }
            }
        }
    }
    libm::atan(max_grad) * (180.0 / PI)
}

/// Runs closed-boundary thermal erosion with conservative `f64` transfers across all 8 neighbors.
///
/// Uses alternating forward/reverse deterministic sweeps so slopes converge rapidly while staying
/// strictly symmetric in bias and conserving the exact height sum (zero mass leaves the grid).
pub fn thermal_erode(
    grid: &mut [f64],
    n: usize,
    spacing_m: f64,
    talus_degrees: f64,
    iterations: u32,
) -> ErosionStats {
    if n < 2 || iterations == 0 {
        return ErosionStats {
            iterations_run: 0,
            droplets_run: 0,
            unsettled_sediment: 0.0,
            max_slope_degrees: max_slope_degrees(grid, n, spacing_m),
        };
    }

    let talus_slope = libm::tan(talus_degrees * (PI / 180.0));
    let mut iter_run = 0_u32;
    let total_cells = n * n;
    let max_tol = 1e-4 * spacing_m;

    for iter in 0..iterations {
        let mut max_excess = 0.0_f64;
        let forward = (iter & 1) == 0;
        for step in 0..total_cells {
            let idx = if forward {
                step
            } else {
                total_cells - 1 - step
            };
            let y = idx / n;
            let x = idx % n;
            let h = grid[idx];

            let mut excesses = [0.0_f64; 8];
            let mut excess_sum = 0.0_f64;
            let mut local_max = 0.0_f64;

            for (k, &(dx, dy, dist_scale)) in NEIGHBORS_8.iter().enumerate() {
                let nx = (x as isize) + dx;
                let ny = (y as isize) + dy;
                if nx < 0 || ny < 0 || nx >= (n as isize) || ny >= (n as isize) {
                    continue;
                }
                let nidx = (ny as usize) * n + (nx as usize);
                let talus_diff = talus_slope * spacing_m * dist_scale;
                let diff = h - grid[nidx] - talus_diff;
                if diff > 0.0 {
                    excesses[k] = diff;
                    excess_sum += diff;
                    if diff > local_max {
                        local_max = diff;
                    }
                }
            }

            if excess_sum <= 0.0 {
                continue;
            }
            if local_max > max_excess {
                max_excess = local_max;
            }

            // Conservative transfer: move half of max excess distributed proportionally.
            let total_move = 0.5 * local_max;
            let mut moved = 0.0_f64;
            for (k, &(dx, dy, _)) in NEIGHBORS_8.iter().enumerate() {
                let ex = excesses[k];
                if ex <= 0.0 {
                    continue;
                }
                let nx = ((x as isize) + dx) as usize;
                let ny = ((y as isize) + dy) as usize;
                let nidx = ny * n + nx;
                let amount = total_move * (ex / excess_sum);
                if amount > 0.0 && amount.is_finite() {
                    grid[nidx] += amount;
                    moved += amount;
                }
            }
            grid[idx] -= moved;
        }
        iter_run = iter + 1;
        if max_excess <= max_tol {
            break;
        }
    }

    ErosionStats {
        iterations_run: iter_run,
        droplets_run: 0,
        unsettled_sediment: 0.0,
        max_slope_degrees: max_slope_degrees(grid, n, spacing_m),
    }
}

#[inline]
fn sample_height_and_grad(grid: &[f64], n: usize, px: f64, py: f64) -> (f64, f64, f64) {
    let max_cell = n - 2;
    let ix = (libm::floor(px) as usize).min(max_cell);
    let iy = (libm::floor(py) as usize).min(max_cell);
    let u = (px - (ix as f64)).clamp(0.0, 1.0);
    let v = (py - (iy as f64)).clamp(0.0, 1.0);

    let h00 = grid[iy * n + ix];
    let h10 = grid[iy * n + ix + 1];
    let h01 = grid[(iy + 1) * n + ix];
    let h11 = grid[(iy + 1) * n + ix + 1];

    let gx = (h10 - h00) * (1.0 - v) + (h11 - h01) * v;
    let gy = (h01 - h00) * (1.0 - u) + (h11 - h10) * u;
    let h = h00 * (1.0 - u) * (1.0 - v) + h10 * u * (1.0 - v) + h01 * (1.0 - u) * v + h11 * u * v;
    (h, gx, gy)
}

#[inline]
fn add_bilinear(grid: &mut [f64], n: usize, px: f64, py: f64, amount: f64) -> f64 {
    if !amount.is_finite() || amount == 0.0 {
        return 0.0;
    }
    let max_cell = n - 2;
    let ix = (libm::floor(px) as usize).min(max_cell);
    let iy = (libm::floor(py) as usize).min(max_cell);
    let u = (px - (ix as f64)).clamp(0.0, 1.0);
    let v = (py - (iy as f64)).clamp(0.0, 1.0);

    let w00 = (1.0 - u) * (1.0 - v);
    let w10 = u * (1.0 - v);
    let w01 = (1.0 - u) * v;
    let w11 = u * v;

    let d00 = amount * w00;
    let d10 = amount * w10;
    let d01 = amount * w01;
    let d11 = amount * w11;

    grid[iy * n + ix] += d00;
    grid[iy * n + ix + 1] += d10;
    grid[(iy + 1) * n + ix] += d01;
    grid[(iy + 1) * n + ix + 1] += d11;

    amount - (d00 + d10 + d01 + d11)
}

/// Runs closed-boundary deterministic droplet hydraulic erosion on `grid` (`n × n`).
///
/// Out-of-bounds droplets stop inside the closed boundary and deposit all remaining sediment.
/// Any residual rounding remainder is returned in `unsettled_sediment` (typically near zero).
pub fn hydraulic_erode(
    grid: &mut [f64],
    n: usize,
    spacing_m: f64,
    params: &HydraulicParams,
) -> ErosionStats {
    if n < 2 || params.droplets == 0 {
        return ErosionStats {
            iterations_run: 0,
            droplets_run: 0,
            unsettled_sediment: 0.0,
            max_slope_degrees: max_slope_degrees(grid, n, spacing_m),
        };
    }

    let max_coord = (n - 1) as f64;
    let mut rng = Rng::new(params.seed);
    let mut unsettled = 0.0_f64;

    for _ in 0..params.droplets {
        let mut pos_x = rng.next_f64() * max_coord;
        let mut pos_y = rng.next_f64() * max_coord;
        let mut dir_x = 0.0_f64;
        let mut dir_y = 0.0_f64;
        let mut speed = 1.0_f64;
        let mut water = 1.0_f64;
        let mut sediment = 0.0_f64;

        for _ in 0..params.max_steps {
            let (h_old, grad_x, grad_y) = sample_height_and_grad(grid, n, pos_x, pos_y);
            // Scale gradient back to per-sample units (already in grid cell space).
            dir_x = dir_x * params.inertia - grad_x * (1.0 - params.inertia);
            dir_y = dir_y * params.inertia - grad_y * (1.0 - params.inertia);
            let len = libm::hypot(dir_x, dir_y);
            if len < 1e-12 || !len.is_finite() {
                let angle = rng.next_f64() * TAU;
                dir_x = libm::cos(angle);
                dir_y = libm::sin(angle);
            } else {
                dir_x /= len;
                dir_y /= len;
            }

            let new_x = pos_x + dir_x;
            let new_y = pos_y + dir_y;
            if new_x < 0.0 || new_x > max_coord || new_y < 0.0 || new_y > max_coord {
                break;
            }

            let (h_new, _, _) = sample_height_and_grad(grid, n, new_x, new_y);
            let delta_h = h_new - h_old;
            if !delta_h.is_finite() {
                break;
            }

            let capacity = (-delta_h).max(0.01) * speed * water * params.sediment_capacity;
            if !capacity.is_finite() {
                break;
            }

            if sediment > capacity || delta_h > 0.0 {
                let amount = if delta_h > 0.0 {
                    delta_h.min(sediment)
                } else {
                    (sediment - capacity) * params.deposit_speed
                };
                let amount = amount.max(0.0).min(sediment);
                if amount > 0.0 && amount.is_finite() {
                    sediment -= amount;
                    unsettled += add_bilinear(grid, n, pos_x, pos_y, amount);
                }
            } else {
                let amount = ((capacity - sediment) * params.erode_speed)
                    .min((-delta_h).max(0.0))
                    .max(0.0);
                if amount > 0.0 && amount.is_finite() {
                    unsettled -= add_bilinear(grid, n, pos_x, pos_y, -amount);
                    sediment += amount;
                }
            }

            let speed_sq = (speed * speed - delta_h * params.gravity).max(0.0);
            speed = if speed_sq.is_finite() {
                libm::sqrt(speed_sq).min(100.0)
            } else {
                1.0
            };
            water *= 1.0 - params.evaporate_speed;
            pos_x = new_x;
            pos_y = new_y;
            if water < 1e-4 {
                break;
            }
        }

        // Closed boundary: deposit all remaining carried sediment back onto the grid.
        if sediment > 0.0 && sediment.is_finite() {
            unsettled += add_bilinear(grid, n, pos_x, pos_y, sediment);
        } else if sediment > 0.0 {
            unsettled += sediment;
        }
    }

    ErosionStats {
        iterations_run: 0,
        droplets_run: params.droplets,
        unsettled_sediment: unsettled,
        max_slope_degrees: max_slope_degrees(grid, n, spacing_m),
    }
}
