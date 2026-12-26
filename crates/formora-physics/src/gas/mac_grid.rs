//! Staggered MAC (Marker-and-Cell) grid storage, interpolation, boundary conditions,
//! and deterministic Z-slab parallel helpers.
use formora_core::gas::{GasBoundaries, GasBoundaryKind};

/// Staggered 3D MAC grid holding cell-centered scalars and face-centered velocities.
///
/// Indexing:
/// - Cell `(i, j, k)`: `i + nx * (j + ny * k)`
/// - `u` face `(i, j, k)` at `(i, j + 0.5, k + 0.5)`: `i + (nx + 1) * (j + ny * k)`
/// - `v` face `(i, j, k)` at `(i + 0.5, j, k + 0.5)`: `i + nx * (j + (ny + 1) * k)`
/// - `w` face `(i, j, k)` at `(i + 0.5, j + 0.5, k)`: `i + nx * (j + ny * k)`
#[derive(Debug, Clone)]
pub struct MacGrid {
    pub nx: usize,
    pub ny: usize,
    pub nz: usize,
    pub dx: f64,
    pub origin: [f64; 3],
    pub boundaries: GasBoundaries,
    pub ambient_temperature: f64,
    // Cell-centered fields (len = nx * ny * nz)
    pub density: Vec<f64>,
    pub temperature: Vec<f64>,
    pub fuel: Vec<f64>,
    pub flame: Vec<f64>,
    pub solid: Vec<u8>,
    /// Solid velocity (m/s) per cell for kinematic obstacles.
    pub solid_vel: Vec<[f64; 3]>,
    /// Warm-started scaled pressure `x = (dt / rho) * p` (len = nx * ny * nz).
    pub pressure: Vec<f64>,
    // Face-centered staggered velocities (m/s)
    pub u: Vec<f64>, // (nx + 1) * ny * nz
    pub v: Vec<f64>, // nx * (ny + 1) * nz
    pub w: Vec<f64>, // nx * ny * (nz + 1)
}

impl MacGrid {
    /// Creates a zero-velocity grid at `ambient_temperature`.
    /// Callers MUST validate dimensions with `formora_core::gas::compute_grid_dims` first.
    pub fn new(
        dims: [u32; 3],
        dx: f64,
        origin: [f64; 3],
        boundaries: GasBoundaries,
        ambient_temperature: f64,
    ) -> Self {
        let nx = dims[0] as usize;
        let ny = dims[1] as usize;
        let nz = dims[2] as usize;
        let cells = nx * ny * nz;
        Self {
            nx,
            ny,
            nz,
            dx,
            origin,
            boundaries,
            ambient_temperature,
            density: vec![0.0; cells],
            temperature: vec![ambient_temperature; cells],
            fuel: vec![0.0; cells],
            flame: vec![0.0; cells],
            solid: vec![0; cells],
            solid_vel: vec![[0.0; 3]; cells],
            pressure: vec![0.0; cells],
            u: vec![0.0; (nx + 1) * ny * nz],
            v: vec![0.0; nx * (ny + 1) * nz],
            w: vec![0.0; nx * ny * (nz + 1)],
        }
    }

    #[inline]
    pub fn cell_count(&self) -> usize {
        self.nx * self.ny * self.nz
    }

    #[inline]
    pub fn cell_idx(&self, i: usize, j: usize, k: usize) -> usize {
        i + self.nx * (j + self.ny * k)
    }

    #[inline]
    pub fn u_idx(&self, i: usize, j: usize, k: usize) -> usize {
        i + (self.nx + 1) * (j + self.ny * k)
    }

    #[inline]
    pub fn v_idx(&self, i: usize, j: usize, k: usize) -> usize {
        i + self.nx * (j + (self.ny + 1) * k)
    }

    #[inline]
    pub fn w_idx(&self, i: usize, j: usize, k: usize) -> usize {
        i + self.nx * (j + self.ny * k)
    }

    #[inline]
    pub fn cell_center(&self, i: usize, j: usize, k: usize) -> [f64; 3] {
        [
            self.origin[0] + (i as f64 + 0.5) * self.dx,
            self.origin[1] + (j as f64 + 0.5) * self.dx,
            self.origin[2] + (k as f64 + 0.5) * self.dx,
        ]
    }

    /// Clears scalar fields inside solid obstacle cells (exact `0.0` density/fuel/flame).
    pub fn clear_inside_solids(&mut self) {
        let amb = self.ambient_temperature;
        for idx in 0..self.solid.len() {
            if self.solid[idx] != 0 {
                self.density[idx] = 0.0;
                self.fuel[idx] = 0.0;
                self.flame[idx] = 0.0;
                self.temperature[idx] = amb;
                self.pressure[idx] = 0.0;
            }
        }
    }

    /// Enforces domain face boundaries (`closed` => normal velocity 0) and obstacle face velocities.
    pub fn enforce_boundaries(&mut self) {
        let nx = self.nx;
        let ny = self.ny;
        let nz = self.nz;

        let c_idx = |i: usize, j: usize, k: usize| i + nx * (j + ny * k);
        let u_idx = |i: usize, j: usize, k: usize| i + (nx + 1) * (j + ny * k);
        let v_idx = |i: usize, j: usize, k: usize| i + nx * (j + (ny + 1) * k);
        let w_idx = |i: usize, j: usize, k: usize| i + nx * (j + ny * k);

        // U faces
        for k in 0..nz {
            for j in 0..ny {
                if self.boundaries.min_x == GasBoundaryKind::Closed {
                    self.u[u_idx(0, j, k)] = 0.0;
                }
                if self.boundaries.max_x == GasBoundaryKind::Closed {
                    self.u[u_idx(nx, j, k)] = 0.0;
                }
                for i in 0..=nx {
                    let left_solid = i > 0 && self.solid[c_idx(i - 1, j, k)] != 0;
                    let right_solid = i < nx && self.solid[c_idx(i, j, k)] != 0;
                    if left_solid || right_solid {
                        let vel = if left_solid && right_solid {
                            0.5 * (self.solid_vel[c_idx(i - 1, j, k)][0]
                                + self.solid_vel[c_idx(i, j, k)][0])
                        } else if left_solid {
                            self.solid_vel[c_idx(i - 1, j, k)][0]
                        } else {
                            self.solid_vel[c_idx(i, j, k)][0]
                        };
                        self.u[u_idx(i, j, k)] = vel;
                    }
                }
            }
        }

        // V faces
        for k in 0..nz {
            for i in 0..nx {
                if self.boundaries.min_y == GasBoundaryKind::Closed {
                    self.v[v_idx(i, 0, k)] = 0.0;
                }
                if self.boundaries.max_y == GasBoundaryKind::Closed {
                    self.v[v_idx(i, ny, k)] = 0.0;
                }
                for j in 0..=ny {
                    let back_solid = j > 0 && self.solid[c_idx(i, j - 1, k)] != 0;
                    let front_solid = j < ny && self.solid[c_idx(i, j, k)] != 0;
                    if back_solid || front_solid {
                        let vel = if back_solid && front_solid {
                            0.5 * (self.solid_vel[c_idx(i, j - 1, k)][1]
                                + self.solid_vel[c_idx(i, j, k)][1])
                        } else if back_solid {
                            self.solid_vel[c_idx(i, j - 1, k)][1]
                        } else {
                            self.solid_vel[c_idx(i, j, k)][1]
                        };
                        self.v[v_idx(i, j, k)] = vel;
                    }
                }
            }
        }

        // W faces
        for j in 0..ny {
            for i in 0..nx {
                if self.boundaries.min_z == GasBoundaryKind::Closed {
                    self.w[w_idx(i, j, 0)] = 0.0;
                }
                if self.boundaries.max_z == GasBoundaryKind::Closed {
                    self.w[w_idx(i, j, nz)] = 0.0;
                }
                for k in 0..=nz {
                    let bot_solid = k > 0 && self.solid[c_idx(i, j, k - 1)] != 0;
                    let top_solid = k < nz && self.solid[c_idx(i, j, k)] != 0;
                    if bot_solid || top_solid {
                        let vel = if bot_solid && top_solid {
                            0.5 * (self.solid_vel[c_idx(i, j, k - 1)][2]
                                + self.solid_vel[c_idx(i, j, k)][2])
                        } else if bot_solid {
                            self.solid_vel[c_idx(i, j, k - 1)][2]
                        } else {
                            self.solid_vel[c_idx(i, j, k)][2]
                        };
                        self.w[w_idx(i, j, k)] = vel;
                    }
                }
            }
        }
    }

    /// Computes maximum velocity magnitude across all faces in deterministic ascending order.
    pub fn max_speed(&self, threads: usize) -> f64 {
        let nx = self.nx;
        let ny = self.ny;
        let nz = self.nz;
        let u = &self.u;
        let v = &self.v;
        let w = &self.w;

        let slice_max: Vec<f64> = parallel_slices(nz, threads, |k| {
            let mut m = 0.0_f64;
            for j in 0..ny {
                let u_off = (nx + 1) * (j + ny * k);
                for i in 0..=nx {
                    let val = u[u_off + i].abs();
                    if val > m || !val.is_finite() {
                        m = val;
                    }
                }
            }
            for j in 0..=ny {
                let v_off = nx * (j + (ny + 1) * k);
                for i in 0..nx {
                    let val = v[v_off + i].abs();
                    if val > m || !val.is_finite() {
                        m = val;
                    }
                }
            }
            for j in 0..ny {
                let w_off = nx * (j + ny * k);
                for i in 0..nx {
                    let val = w[w_off + i].abs();
                    if val > m || !val.is_finite() {
                        m = val;
                    }
                }
            }
            m
        });

        let mut max_val = 0.0_f64;
        for s in slice_max {
            if !s.is_finite() {
                return f64::NAN;
            }
            if s > max_val {
                max_val = s;
            }
        }
        // Include top W cap slice k = nz.
        let top_off = nx * ny * nz;
        for &wv in w.iter().skip(top_off).take(nx * ny) {
            let val = wv.abs();
            if !val.is_finite() {
                return f64::NAN;
            }
            if val > max_val {
                max_val = val;
            }
        }
        max_val
    }

    /// Computes maximum absolute discrete divergence across all fluid cells (`1/s`).
    pub fn max_divergence(&self, threads: usize) -> f64 {
        let nx = self.nx;
        let ny = self.ny;
        let nz = self.nz;
        let inv_dx = 1.0 / self.dx;
        let u = &self.u;
        let v = &self.v;
        let w = &self.w;
        let solid = &self.solid;

        let slice_max: Vec<f64> = parallel_slices(nz, threads, |k| {
            let mut m = 0.0_f64;
            for j in 0..ny {
                for i in 0..nx {
                    let c = i + nx * (j + ny * k);
                    if solid[c] != 0 {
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
}

/// Trilinearly samples a field of dimensions `(sx, sy, sz)` at continuous index-space `(gx, gy, gz)`.
/// Also returns `(min, max)` of the 8 surrounding stencil samples for MacCormack clamping.
#[inline]
pub fn sample_trilinear_minmax(
    field: &[f64],
    sx: usize,
    sy: usize,
    sz: usize,
    gx: f64,
    gy: f64,
    gz: f64,
) -> (f64, f64, f64) {
    let fx = gx.clamp(0.0, (sx.saturating_sub(1)) as f64);
    let fy = gy.clamp(0.0, (sy.saturating_sub(1)) as f64);
    let fz = gz.clamp(0.0, (sz.saturating_sub(1)) as f64);

    let i0 = (libm::floor(fx) as usize).min(sx.saturating_sub(1));
    let j0 = (libm::floor(fy) as usize).min(sy.saturating_sub(1));
    let k0 = (libm::floor(fz) as usize).min(sz.saturating_sub(1));
    let i1 = (i0 + 1).min(sx.saturating_sub(1));
    let j1 = (j0 + 1).min(sy.saturating_sub(1));
    let k1 = (k0 + 1).min(sz.saturating_sub(1));

    let tx = (fx - i0 as f64).clamp(0.0, 1.0);
    let ty = (fy - j0 as f64).clamp(0.0, 1.0);
    let tz = (fz - k0 as f64).clamp(0.0, 1.0);

    let idx = |i: usize, j: usize, k: usize| i + sx * (j + sy * k);
    let c000 = field[idx(i0, j0, k0)];
    let c100 = field[idx(i1, j0, k0)];
    let c010 = field[idx(i0, j1, k0)];
    let c110 = field[idx(i1, j1, k0)];
    let c001 = field[idx(i0, j0, k1)];
    let c101 = field[idx(i1, j0, k1)];
    let c011 = field[idx(i0, j1, k1)];
    let c111 = field[idx(i1, j1, k1)];

    let c00 = c000 + (c100 - c000) * tx;
    let c10 = c010 + (c110 - c010) * tx;
    let c01 = c001 + (c101 - c001) * tx;
    let c11 = c011 + (c111 - c011) * tx;
    let c0 = c00 + (c10 - c00) * ty;
    let c1 = c01 + (c11 - c01) * ty;
    let val = c0 + (c1 - c0) * tz;

    let min_v = c000
        .min(c100)
        .min(c010)
        .min(c110)
        .min(c001)
        .min(c101)
        .min(c011)
        .min(c111);
    let max_v = c000
        .max(c100)
        .max(c010)
        .max(c110)
        .max(c001)
        .max(c101)
        .max(c011)
        .max(c111);
    (val, min_v, max_v)
}

/// Samples staggered velocity `(u, v, w)` at continuous cell-index position `(px, py, pz)`
/// where cell `(i, j, k)` center is at `(i + 0.5, j + 0.5, k + 0.5)`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn sample_velocity_at_cell_coords(
    u: &[f64],
    v: &[f64],
    w: &[f64],
    nx: usize,
    ny: usize,
    nz: usize,
    px: f64,
    py: f64,
    pz: f64,
) -> [f64; 3] {
    let ux = sample_trilinear_minmax(u, nx + 1, ny, nz, px, py - 0.5, pz - 0.5).0;
    let vy = sample_trilinear_minmax(v, nx, ny + 1, nz, px - 0.5, py, pz - 0.5).0;
    let wz = sample_trilinear_minmax(w, nx, ny, nz + 1, px - 0.5, py - 0.5, pz).0;
    [ux, vy, wz]
}

/// Evaluates `f(k)` for every slice `k in 0..nz`, optionally across up to `threads` worker threads,
/// and returns results strictly ordered by ascending `k`.
///
/// Because each slice result depends only on `k` and immutable inputs, folding the returned
/// `Vec<T>` sequentially produces bit-identical results for any thread count.
pub fn parallel_slices<T, F>(nz: usize, threads: usize, f: F) -> Vec<T>
where
    T: Send,
    F: Fn(usize) -> T + Sync,
{
    let workers = threads.clamp(1, 64).min(nz.max(1));
    if workers <= 1 || nz <= 1 {
        return (0..nz).map(&f).collect();
    }
    let chunk = nz.div_ceil(workers);
    let mut parts: Vec<Vec<T>> = std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(workers);
        let mut start = 0usize;
        while start < nz {
            let end = (start + chunk).min(nz);
            let f_ref = &f;
            handles.push(s.spawn(move || (start..end).map(f_ref).collect::<Vec<T>>()));
            start = end;
        }
        let mut collected = Vec::with_capacity(handles.len());
        for h in handles {
            match h.join() {
                Ok(v) => collected.push(v),
                Err(_) => return Vec::new(),
            }
        }
        collected
    });
    if parts.is_empty() {
        // Fallback deterministically if a worker ever failed to spawn/join.
        return (0..nz).map(&f).collect();
    }
    let mut out = Vec::with_capacity(nz);
    for part in &mut parts {
        out.append(part);
    }
    out
}

/// Splits a mutable slice of length `nz * stride` into Z-slices and processes each slice `k`
/// across up to `threads` worker threads with zero aliasing and deterministic output.
pub fn parallel_write_slices<T, F>(buf: &mut [T], nz: usize, stride: usize, threads: usize, f: F)
where
    T: Send,
    F: Fn(usize, &mut [T]) + Sync,
{
    if nz == 0 || stride == 0 {
        return;
    }
    let workers = threads.clamp(1, 64).min(nz);
    if workers <= 1 || nz <= 1 {
        for (k, slice) in buf.chunks_exact_mut(stride).enumerate().take(nz) {
            f(k, slice);
        }
        return;
    }
    let slices_per_worker = nz.div_ceil(workers);
    let chunk_len = slices_per_worker * stride;
    std::thread::scope(|s| {
        for (w_idx, chunk) in buf.chunks_mut(chunk_len).enumerate() {
            let start_k = w_idx * slices_per_worker;
            let f_ref = &f;
            s.spawn(move || {
                for (local_k, slice) in chunk.chunks_exact_mut(stride).enumerate() {
                    let k = start_k + local_k;
                    if k < nz {
                        f_ref(k, slice);
                    }
                }
            });
        }
    });
}
