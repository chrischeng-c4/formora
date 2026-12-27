//! Incompressible APIC/FLIP free-surface liquid solver reusing `#170`'s staggered MAC grid
//! and deterministic Jacobi-PCG pressure projection. See `docs/liquids.md`.
pub mod ops;
pub mod pressure;
pub mod surface;

use crate::gas::GasObstacle;
use crate::gas::mac_grid::{MacGrid, parallel_slices, parallel_write_slices};
use crate::{Filter, World};
use formora_core::error::{Code, Error};
use formora_core::gas::GasBoundaryKind;
use formora_core::liquid::{LiquidDomain, LiquidFrameStats, MAX_LIQUID_SPEED};
use formora_core::operation::Result;
use formora_core::sim_cache::{PointCloudSample, VariableMeshSample};
use pressure::{CELL_AIR, CELL_FLUID, CELL_SOLID, project_free_surface};
use sha2::{Digest, Sha256};

/// Magic bytes for binary liquid solver checkpoints (`FLIQ`).
pub const LIQUID_CHECKPOINT_MAGIC: &[u8; 4] = b"FLIQ";
/// Current binary liquid checkpoint format version.
pub const LIQUID_CHECKPOINT_VERSION: u32 = 1;
/// Surface mesh isovalue for normalized cell density (`1.0` inside bulk fluid, `0.0` in air).
const SURFACE_ISO: f64 = 0.5;
/// Small margin keeping particles strictly inside closed domain walls (fraction of `dx`).
const WALL_EPS_FRAC: f64 = 1e-4;

/// Single APIC/FLIP liquid particle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Particle {
    pub pos: [f64; 3],
    pub vel: [f64; 3],
    /// Affine velocity gradient matrix rows `[du/dx..], [dv/dx..], [dw/dx..]` (`1/s`).
    pub c: [[f64; 3]; 3],
}

/// Output produced by stepping one liquid frame.
#[derive(Debug, Clone)]
pub struct LiquidFrameOutput {
    pub stats: LiquidFrameStats,
    pub mesh: VariableMeshSample,
    pub points: PointCloudSample,
}

/// Complete stateful APIC/FLIP liquid solver for a single domain.
#[derive(Debug, Clone)]
pub struct LiquidSolver {
    pub id: String,
    pub domain: LiquidDomain,
    pub grid: MacGrid,
    pub cell_type: Vec<u8>,
    pub cell_mass: Vec<f64>,
    pub particles: Vec<Particle>,
    pub rest_mass: f64,
    pub frame: u32,
}

impl LiquidSolver {
    /// Validates domain dimensions before allocating the MAC grid and seeds initial liquid shapes.
    pub fn new(id: impl Into<String>, domain: LiquidDomain) -> Result<Self> {
        let dims = domain.validate_checked("")?;
        let grid = MacGrid::new(
            dims,
            domain.voxel_size,
            domain.bounds[0],
            domain.boundaries,
            0.0,
        );
        let cells = grid.cell_count();
        let ppa = domain.particles_per_axis as usize;
        let rest_mass = (ppa * ppa * ppa) as f64;
        let dx = domain.voxel_size;
        let origin = domain.bounds[0];

        let mut particles = Vec::new();
        if !domain.initial.is_empty() {
            for k in 0..grid.nz {
                for j in 0..grid.ny {
                    for i in 0..grid.nx {
                        for sz in 0..ppa {
                            let z = origin[2] + (k as f64 + (sz as f64 + 0.5) / ppa as f64) * dx;
                            for sy in 0..ppa {
                                let y =
                                    origin[1] + (j as f64 + (sy as f64 + 0.5) / ppa as f64) * dx;
                                for sx in 0..ppa {
                                    let x = origin[0]
                                        + (i as f64 + (sx as f64 + 0.5) / ppa as f64) * dx;
                                    let p = [x, y, z];
                                    if domain.initial.iter().any(|s| s.contains_point(p)) {
                                        particles.push(Particle {
                                            pos: p,
                                            vel: [0.0; 3],
                                            c: [[0.0; 3]; 3],
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        Ok(Self {
            id: id.into(),
            domain,
            grid,
            cell_type: vec![CELL_AIR; cells],
            cell_mass: vec![0.0; cells],
            particles,
            rest_mass,
            frame: 0,
        })
    }

    /// Voxelizes static & kinematic obstacles into `grid.solid` and `grid.solid_vel`.
    fn voxelize_obstacles(&mut self, obstacles: &[GasObstacle], complex: Option<&World>) {
        let nx = self.grid.nx;
        let ny = self.grid.ny;
        let nz = self.grid.nz;
        let dx = self.grid.dx;
        let origin = self.grid.origin;

        self.grid.solid.fill(0);
        self.grid.solid_vel.fill([0.0; 3]);

        if !obstacles.is_empty() || complex.is_some() {
            let filter = Filter::default();
            for k in 0..nz {
                for j in 0..ny {
                    for i in 0..nx {
                        let p = [
                            origin[0] + (i as f64 + 0.5) * dx,
                            origin[1] + (j as f64 + 0.5) * dx,
                            origin[2] + (k as f64 + 0.5) * dx,
                        ];
                        let mut hit_vel = None;
                        for obs in obstacles {
                            if obs.contains_analytic(p) {
                                hit_vel = Some(obs.linear_velocity);
                                break;
                            }
                        }
                        if hit_vel.is_none() {
                            if let Some(world) = complex {
                                if let Ok(Some(pt)) = world.closest_point(p, dx * 0.5, &filter) {
                                    if pt.distance == 0.0 {
                                        hit_vel = Some([0.0; 3]);
                                    }
                                }
                            }
                        }
                        if let Some(vel) = hit_vel {
                            let c = self.grid.cell_idx(i, j, k);
                            self.grid.solid[c] = 1;
                            self.grid.solid_vel[c] = vel;
                        }
                    }
                }
            }
        }
    }

    /// Advances the simulation by one frame of duration `dt` seconds using `threads` workers.
    ///
    /// Returns [`LiquidFrameOutput`] containing the closed surface mesh, point cloud, and stats.
    pub fn step_frame(
        &mut self,
        dt: f64,
        gravity: [f64; 3],
        obstacles: &[GasObstacle],
        complex: Option<&World>,
        threads: usize,
    ) -> Result<LiquidFrameOutput> {
        let next_frame = self.frame + 1;
        if !dt.is_finite() || dt <= 0.0 {
            return Err(unstable_err(
                next_frame,
                &format!("invalid timestep dt={dt}"),
            ));
        }
        let workers = threads.clamp(1, 64);

        // 1. Voxelize static & kinematic obstacles.
        self.voxelize_obstacles(obstacles, complex);

        // 2. Deterministic Z-slab APIC Particle-to-Grid (P2G) transfer + cell classification.
        let (u_valid, v_valid, w_valid) = self.p2g_apic(workers, next_frame)?;

        // Save pre-force velocities if FLIP blending is enabled.
        let flip_ratio = self.domain.flip_ratio;
        let pre_u = if flip_ratio > 0.0 {
            Some(self.grid.u.clone())
        } else {
            None
        };
        let pre_v = if flip_ratio > 0.0 {
            Some(self.grid.v.clone())
        } else {
            None
        };
        let pre_w = if flip_ratio > 0.0 {
            Some(self.grid.w.clone())
        } else {
            None
        };

        // 3. Apply external gravity uniformly to every non-solid, non-closed face adjacent to at
        //    least one FLUID cell (including fluid-air free-surface faces for exact hydrostatic balance).
        self.apply_gravity(dt, gravity);

        // 4. Free-surface Jacobi-PCG pressure projection (Dirichlet p=0 on AIR/open faces).
        let max_divergence = project_free_surface(
            &mut self.grid,
            &self.cell_type,
            self.domain.pressure_tolerance,
            self.domain.max_pressure_iterations,
            workers,
            next_frame,
        )?;

        // Build mask of faces adjacent to at least one FLUID cell (and not blocked by solid).
        let nx = self.grid.nx;
        let ny = self.grid.ny;
        let nz = self.grid.nz;
        let mut active_u = u_valid;
        let mut active_v = v_valid;
        let mut active_w = w_valid;
        mark_fluid_adjacent_faces(
            &self.cell_type,
            nx,
            ny,
            nz,
            &mut active_u,
            &mut active_v,
            &mut active_w,
        );
        // 1-ring velocity extrapolation into immediate air neighbor faces so surface particles
        // do not feel artificial drag from unpopulated zero air faces.
        extrapolate_faces_one_ring(&mut self.grid.u, &active_u, nx + 1, ny, nz);
        extrapolate_faces_one_ring(&mut self.grid.v, &active_v, nx, ny + 1, nz);
        extrapolate_faces_one_ring(&mut self.grid.w, &active_w, nx, ny, nz + 1);
        self.grid.enforce_boundaries();

        // 5. Grid-to-Particle (G2P) APIC/FLIP transfer + clamped RK2 advection + boundary/obstacle resolution.
        self.g2p_and_advect(
            dt,
            flip_ratio,
            pre_u.as_deref(),
            pre_v.as_deref(),
            pre_w.as_deref(),
            obstacles,
            complex,
            workers,
            next_frame,
        )?;

        // 6. Implicit position-only density projection (Kugelstadt et al. 2019): pushes particles
        //    smoothly out of over-compressed cells (`rho > 1.05 * rest_mass`) using the same
        //    Dirichlet/Neumann free-surface topology without modifying divergence-free velocities.
        //    Completely skipped when resting hydrostatic tanks stay at `rho <= 1.05 * rest_mass`.
        let moved = self.regularize_positions(obstacles, complex, workers);

        // 7. Reconstruct density field from final particle positions and extract closed manifold mesh.
        if moved {
            self.rebuild_cell_mass(workers);
        }
        let density_field: Vec<f64> = self
            .cell_mass
            .iter()
            .map(|&m| (m / self.rest_mass).clamp(0.0, 1.0))
            .collect();
        let mesh = surface::extract_surface_mesh(
            &density_field,
            nx,
            ny,
            nz,
            self.grid.dx,
            self.grid.origin,
            SURFACE_ISO,
        );
        let metrics = surface::measure_mesh(&mesh.positions, &mesh.triangles);

        // 8. Compute deterministic per-frame diagnostics.
        let mut max_speed = 0.0_f64;
        let mut p_min = [f64::INFINITY; 3];
        let mut p_max = [f64::NEG_INFINITY; 3];
        let mut positions = Vec::with_capacity(self.particles.len());
        let mut velocities = Vec::with_capacity(self.particles.len());
        for p in &self.particles {
            let speed = libm::sqrt(p.vel[0] * p.vel[0] + p.vel[1] * p.vel[1] + p.vel[2] * p.vel[2]);
            if !speed.is_finite() || speed > MAX_LIQUID_SPEED {
                return Err(unstable_err(
                    next_frame,
                    &format!("particle speed {speed} exceeds limit"),
                ));
            }
            if speed > max_speed {
                max_speed = speed;
            }
            for a in 0..3 {
                if p.pos[a] < p_min[a] {
                    p_min[a] = p.pos[a];
                }
                if p.pos[a] > p_max[a] {
                    p_max[a] = p.pos[a];
                }
            }
            positions.push(p.pos);
            velocities.push(p.vel);
        }

        let bounds = (!self.particles.is_empty()).then_some([p_min, p_max]);
        let stats = LiquidFrameStats {
            volume: metrics.volume,
            max_speed,
            max_divergence,
            closed: metrics.closed,
            particle_count: self.particles.len() as u64,
            vertex_count: mesh.positions.len() as u64,
            triangle_count: mesh.triangles.len() as u64,
            bounds,
        };
        let points = PointCloudSample {
            positions,
            velocities: Some(velocities),
            radii: None,
        };
        self.frame = next_frame;

        Ok(LiquidFrameOutput {
            stats,
            mesh,
            points,
        })
    }

    /// Deterministic Z-slab APIC P2G transfer returning face weight flags.
    fn p2g_apic(&mut self, threads: usize, frame: u32) -> Result<(Vec<u8>, Vec<u8>, Vec<u8>)> {
        let nx = self.grid.nx;
        let ny = self.grid.ny;
        let nz = self.grid.nz;
        let dx = self.grid.dx;
        let origin = self.grid.origin;
        let cells = nx * ny * nz;
        let u_len = (nx + 1) * ny * nz;
        let v_len = nx * (ny + 1) * nz;
        let w_len = nx * ny * (nz + 1);

        // Bucket particle indices by cell k in ascending particle index order.
        let mut counts = vec![0usize; nz];
        let mut p_ks = Vec::with_capacity(self.particles.len());
        for p in &self.particles {
            if !p.pos.iter().all(|v| v.is_finite()) || !p.vel.iter().all(|v| v.is_finite()) {
                return Err(unstable_err(frame, "non-finite particle state in P2G"));
            }
            let kf = libm::floor((p.pos[2] - origin[2]) / dx) as isize;
            let k = kf.clamp(0, (nz.saturating_sub(1)) as isize) as usize;
            counts[k] += 1;
            p_ks.push(k);
        }
        let mut offsets = vec![0usize; nz + 1];
        for k in 0..nz {
            offsets[k + 1] = offsets[k] + counts[k];
        }
        let mut cursor = offsets[..nz].to_vec();
        let mut order = vec![0usize; self.particles.len()];
        for (p_idx, &k) in p_ks.iter().enumerate() {
            order[cursor[k]] = p_idx;
            cursor[k] += 1;
        }

        let particles = &self.particles;
        let u_stride = (nx + 1) * ny;
        let v_stride = nx * (ny + 1);
        let w_stride = nx * ny;
        let c_stride = nx * ny;

        struct SlabAccum {
            k_lo: usize,
            u_num: Vec<f64>,
            u_den: Vec<f64>,
            v_num: Vec<f64>,
            v_den: Vec<f64>,
            w_num: Vec<f64>,
            w_den: Vec<f64>,
            mass: Vec<f64>,
            fluid: Vec<u8>,
        }

        let slabs: Vec<SlabAccum> = parallel_slices(nz, threads, |k| {
            let k_lo = k.saturating_sub(1);
            let k_hi_cell = (k + 1).min(nz - 1);
            let z_cell_slices = k_hi_cell - k_lo + 1;
            let k_hi_w = (k + 1).min(nz);
            let z_w_slices = k_hi_w - k_lo + 1;

            let start = offsets[k];
            let end = offsets[k + 1];
            if start == end {
                return SlabAccum {
                    k_lo,
                    u_num: Vec::new(),
                    u_den: Vec::new(),
                    v_num: Vec::new(),
                    v_den: Vec::new(),
                    w_num: Vec::new(),
                    w_den: Vec::new(),
                    mass: Vec::new(),
                    fluid: Vec::new(),
                };
            }
            let mut u_num = vec![0.0_f64; z_cell_slices * u_stride];
            let mut u_den = vec![0.0_f64; z_cell_slices * u_stride];
            let mut v_num = vec![0.0_f64; z_cell_slices * v_stride];
            let mut v_den = vec![0.0_f64; z_cell_slices * v_stride];
            let mut w_num = vec![0.0_f64; z_w_slices * w_stride];
            let mut w_den = vec![0.0_f64; z_w_slices * w_stride];
            let mut mass = vec![0.0_f64; z_cell_slices * c_stride];
            let mut fluid = vec![0u8; z_cell_slices * c_stride];
            for &p_idx in &order[start..end] {
                let p = &particles[p_idx];
                let px = (p.pos[0] - origin[0]) / dx;
                let py = (p.pos[1] - origin[1]) / dx;
                let pz = (p.pos[2] - origin[2]) / dx;

                // Mark containing cell as FLUID.
                let ci = (libm::floor(px) as isize).clamp(0, nx as isize - 1) as usize;
                let cj = (libm::floor(py) as isize).clamp(0, ny as isize - 1) as usize;
                let ck = (libm::floor(pz) as isize).clamp(0, nz as isize - 1) as usize;
                fluid[(ck - k_lo) * c_stride + ci + nx * cj] = 1;

                // Cell-centered trilinear mass splat.
                splat_trilinear_slab(
                    &mut mass,
                    None,
                    nx,
                    ny,
                    nz,
                    k_lo,
                    z_cell_slices,
                    px - 0.5,
                    py - 0.5,
                    pz - 0.5,
                    1.0,
                    dx,
                    [0.0; 3],
                    [0.5, 0.5, 0.5],
                    [px, py, pz],
                );

                // U face APIC splat.
                splat_trilinear_slab(
                    &mut u_num,
                    Some(&mut u_den),
                    nx + 1,
                    ny,
                    nz,
                    k_lo,
                    z_cell_slices,
                    px,
                    py - 0.5,
                    pz - 0.5,
                    p.vel[0],
                    dx,
                    p.c[0],
                    [0.0, 0.5, 0.5],
                    [px, py, pz],
                );

                // V face APIC splat.
                splat_trilinear_slab(
                    &mut v_num,
                    Some(&mut v_den),
                    nx,
                    ny + 1,
                    nz,
                    k_lo,
                    z_cell_slices,
                    px - 0.5,
                    py,
                    pz - 0.5,
                    p.vel[1],
                    dx,
                    p.c[1],
                    [0.5, 0.0, 0.5],
                    [px, py, pz],
                );

                // W face APIC splat.
                splat_trilinear_slab(
                    &mut w_num,
                    Some(&mut w_den),
                    nx,
                    ny,
                    nz + 1,
                    k_lo,
                    z_w_slices,
                    px - 0.5,
                    py - 0.5,
                    pz,
                    p.vel[2],
                    dx,
                    p.c[2],
                    [0.5, 0.5, 0.0],
                    [px, py, pz],
                );
            }

            SlabAccum {
                k_lo,
                u_num,
                u_den,
                v_num,
                v_den,
                w_num,
                w_den,
                mass,
                fluid,
            }
        });

        let mut u_num = vec![0.0_f64; u_len];
        let mut u_den = vec![0.0_f64; u_len];
        let mut v_num = vec![0.0_f64; v_len];
        let mut v_den = vec![0.0_f64; v_len];
        let mut w_num = vec![0.0_f64; w_len];
        let mut w_den = vec![0.0_f64; w_len];
        self.cell_mass.fill(0.0);
        for c in 0..cells {
            self.cell_type[c] = if self.grid.solid[c] != 0 {
                CELL_SOLID
            } else {
                CELL_AIR
            };
        }

        // Strict ascending slab fold for bit-identical determinism across thread counts.
        for slab in slabs {
            if slab.mass.is_empty() {
                continue;
            }
            let base_c = slab.k_lo * c_stride;
            for (idx, &m) in slab.mass.iter().enumerate() {
                self.cell_mass[base_c + idx] += m;
            }
            for (idx, &f) in slab.fluid.iter().enumerate() {
                if f != 0 && self.cell_type[base_c + idx] != CELL_SOLID {
                    self.cell_type[base_c + idx] = CELL_FLUID;
                }
            }
            let base_u = slab.k_lo * u_stride;
            for (idx, (&n, &d)) in slab.u_num.iter().zip(slab.u_den.iter()).enumerate() {
                u_num[base_u + idx] += n;
                u_den[base_u + idx] += d;
            }
            let base_v = slab.k_lo * v_stride;
            for (idx, (&n, &d)) in slab.v_num.iter().zip(slab.v_den.iter()).enumerate() {
                v_num[base_v + idx] += n;
                v_den[base_v + idx] += d;
            }
            let base_w = slab.k_lo * w_stride;
            for (idx, (&n, &d)) in slab.w_num.iter().zip(slab.w_den.iter()).enumerate() {
                w_num[base_w + idx] += n;
                w_den[base_w + idx] += d;
            }
        }

        let mut u_valid = vec![0u8; u_len];
        for i in 0..u_len {
            if u_den[i] > 1e-12 {
                self.grid.u[i] = u_num[i] / u_den[i];
                u_valid[i] = 1;
            } else {
                self.grid.u[i] = 0.0;
            }
        }
        let mut v_valid = vec![0u8; v_len];
        for i in 0..v_len {
            if v_den[i] > 1e-12 {
                self.grid.v[i] = v_num[i] / v_den[i];
                v_valid[i] = 1;
            } else {
                self.grid.v[i] = 0.0;
            }
        }
        let mut w_valid = vec![0u8; w_len];
        for i in 0..w_len {
            if w_den[i] > 1e-12 {
                self.grid.w[i] = w_num[i] / w_den[i];
                w_valid[i] = 1;
            } else {
                self.grid.w[i] = 0.0;
            }
        }
        self.grid.enforce_boundaries();
        Ok((u_valid, v_valid, w_valid))
    }

    /// Rebuilds `cell_mass` deterministically from final particle positions for surface extraction.
    fn rebuild_cell_mass(&mut self, threads: usize) {
        let nx = self.grid.nx;
        let ny = self.grid.ny;
        let nz = self.grid.nz;
        let dx = self.grid.dx;
        let origin = self.grid.origin;
        let c_stride = nx * ny;

        let mut counts = vec![0usize; nz];
        let mut p_ks = Vec::with_capacity(self.particles.len());
        for p in &self.particles {
            let kf = libm::floor((p.pos[2] - origin[2]) / dx) as isize;
            let k = kf.clamp(0, (nz.saturating_sub(1)) as isize) as usize;
            counts[k] += 1;
            p_ks.push(k);
        }
        let mut offsets = vec![0usize; nz + 1];
        for k in 0..nz {
            offsets[k + 1] = offsets[k] + counts[k];
        }
        let mut cursor = offsets[..nz].to_vec();
        let mut order = vec![0usize; self.particles.len()];
        for (p_idx, &k) in p_ks.iter().enumerate() {
            order[cursor[k]] = p_idx;
            cursor[k] += 1;
        }

        let particles = &self.particles;
        let slabs: Vec<(usize, Vec<f64>)> = parallel_slices(nz, threads, |k| {
            let k_lo = k.saturating_sub(1);
            let k_hi = (k + 1).min(nz - 1);
            let z_slices = k_hi - k_lo + 1;
            let start = offsets[k];
            let end = offsets[k + 1];
            if start == end {
                return (k_lo, Vec::new());
            }
            let mut mass = vec![0.0_f64; z_slices * c_stride];
            for &p_idx in &order[start..end] {
                let p = &particles[p_idx];
                let px = (p.pos[0] - origin[0]) / dx;
                let py = (p.pos[1] - origin[1]) / dx;
                let pz = (p.pos[2] - origin[2]) / dx;
                splat_trilinear_slab(
                    &mut mass,
                    None,
                    nx,
                    ny,
                    nz,
                    k_lo,
                    z_slices,
                    px - 0.5,
                    py - 0.5,
                    pz - 0.5,
                    1.0,
                    dx,
                    [0.0; 3],
                    [0.5, 0.5, 0.5],
                    [px, py, pz],
                );
            }
            (k_lo, mass)
        });

        self.cell_mass.fill(0.0);
        for (k_lo, mass) in slabs {
            if mass.is_empty() {
                continue;
            }
            let base = k_lo * c_stride;
            for (idx, m) in mass.into_iter().enumerate() {
                self.cell_mass[base + idx] += m;
            }
        }
    }

    /// Applies external gravity to all non-solid, non-closed faces adjacent to at least one FLUID cell.
    fn apply_gravity(&mut self, dt: f64, gravity: [f64; 3]) {
        let nx = self.grid.nx;
        let ny = self.grid.ny;
        let nz = self.grid.nz;
        let ct = &self.cell_type;
        let gx_dt = gravity[0] * dt;
        let gy_dt = gravity[1] * dt;
        let gz_dt = gravity[2] * dt;
        let b = self.grid.boundaries;

        if gx_dt != 0.0 {
            for k in 0..nz {
                for j in 0..ny {
                    for i in 0..=nx {
                        if i == 0 {
                            if b.min_x == GasBoundaryKind::Open
                                && ct[nx * (j + ny * k)] == CELL_FLUID
                            {
                                self.grid.u[i + (nx + 1) * (j + ny * k)] += gx_dt;
                            }
                        } else if i == nx {
                            if b.max_x == GasBoundaryKind::Open
                                && ct[(nx - 1) + nx * (j + ny * k)] == CELL_FLUID
                            {
                                self.grid.u[i + (nx + 1) * (j + ny * k)] += gx_dt;
                            }
                        } else {
                            let l = ct[(i - 1) + nx * (j + ny * k)];
                            let r = ct[i + nx * (j + ny * k)];
                            if (l == CELL_FLUID || r == CELL_FLUID)
                                && l != CELL_SOLID
                                && r != CELL_SOLID
                            {
                                self.grid.u[i + (nx + 1) * (j + ny * k)] += gx_dt;
                            }
                        }
                    }
                }
            }
        }

        if gy_dt != 0.0 {
            for k in 0..nz {
                for j in 0..=ny {
                    for i in 0..nx {
                        if j == 0 {
                            if b.min_y == GasBoundaryKind::Open
                                && ct[i + nx * (ny * k)] == CELL_FLUID
                            {
                                self.grid.v[i + nx * (j + (ny + 1) * k)] += gy_dt;
                            }
                        } else if j == ny {
                            if b.max_y == GasBoundaryKind::Open
                                && ct[i + nx * ((ny - 1) + ny * k)] == CELL_FLUID
                            {
                                self.grid.v[i + nx * (j + (ny + 1) * k)] += gy_dt;
                            }
                        } else {
                            let bk = ct[i + nx * ((j - 1) + ny * k)];
                            let fr = ct[i + nx * (j + ny * k)];
                            if (bk == CELL_FLUID || fr == CELL_FLUID)
                                && bk != CELL_SOLID
                                && fr != CELL_SOLID
                            {
                                self.grid.v[i + nx * (j + (ny + 1) * k)] += gy_dt;
                            }
                        }
                    }
                }
            }
        }

        if gz_dt != 0.0 {
            for k in 0..=nz {
                for j in 0..ny {
                    for i in 0..nx {
                        if k == 0 {
                            if b.min_z == GasBoundaryKind::Open && ct[i + nx * j] == CELL_FLUID {
                                self.grid.w[i + nx * (j + ny * k)] += gz_dt;
                            }
                        } else if k == nz {
                            if b.max_z == GasBoundaryKind::Open
                                && ct[i + nx * (j + ny * (nz - 1))] == CELL_FLUID
                            {
                                self.grid.w[i + nx * (j + ny * k)] += gz_dt;
                            }
                        } else {
                            let bt = ct[i + nx * (j + ny * (k - 1))];
                            let tp = ct[i + nx * (j + ny * k)];
                            if (bt == CELL_FLUID || tp == CELL_FLUID)
                                && bt != CELL_SOLID
                                && tp != CELL_SOLID
                            {
                                self.grid.w[i + nx * (j + ny * k)] += gz_dt;
                            }
                        }
                    }
                }
            }
        }

        self.grid.enforce_boundaries();
    }

    /// Parallel, deterministic G2P transfer + RK2 advection + obstacle & boundary enforcement.
    #[allow(clippy::too_many_arguments)]
    fn g2p_and_advect(
        &mut self,
        dt: f64,
        flip_ratio: f64,
        pre_u: Option<&[f64]>,
        pre_v: Option<&[f64]>,
        pre_w: Option<&[f64]>,
        obstacles: &[GasObstacle],
        complex: Option<&World>,
        threads: usize,
        frame: u32,
    ) -> Result<()> {
        let nx = self.grid.nx;
        let ny = self.grid.ny;
        let nz = self.grid.nz;
        let dx = self.grid.dx;
        let origin = self.grid.origin;
        let b_min = self.domain.bounds[0];
        let b_max = self.domain.bounds[1];
        let bounds = self.domain.boundaries;
        let eps = dx * WALL_EPS_FRAC;
        let u = &self.grid.u;
        let v = &self.grid.v;
        let w = &self.grid.w;

        let n = self.particles.len();
        if n == 0 {
            return Ok(());
        }
        let workers = threads.clamp(1, 64).min(n);
        let chunk_size = n.div_ceil(workers);
        let mut keep = vec![true; n];

        let run_chunk = |p_slice: &mut [Particle], k_slice: &mut [bool]| {
            for (p, alive) in p_slice.iter_mut().zip(k_slice.iter_mut()) {
                let px = (p.pos[0] - origin[0]) / dx;
                let py = (p.pos[1] - origin[1]) / dx;
                let pz = (p.pos[2] - origin[2]) / dx;

                let (pic_u, grad_u) =
                    sample_trilinear_with_grad(u, nx + 1, ny, nz, px, py - 0.5, pz - 0.5, dx);
                let (pic_v, grad_v) =
                    sample_trilinear_with_grad(v, nx, ny + 1, nz, px - 0.5, py, pz - 0.5, dx);
                let (pic_w, grad_w) =
                    sample_trilinear_with_grad(w, nx, ny, nz + 1, px - 0.5, py - 0.5, pz, dx);

                let pic = [pic_u, pic_v, pic_w];
                let new_vel = if flip_ratio > 0.0 {
                    if let (Some(pu), Some(pv), Some(pw)) = (pre_u, pre_v, pre_w) {
                        let old_u = sample_trilinear_with_grad(
                            pu,
                            nx + 1,
                            ny,
                            nz,
                            px,
                            py - 0.5,
                            pz - 0.5,
                            dx,
                        )
                        .0;
                        let old_v = sample_trilinear_with_grad(
                            pv,
                            nx,
                            ny + 1,
                            nz,
                            px - 0.5,
                            py,
                            pz - 0.5,
                            dx,
                        )
                        .0;
                        let old_w = sample_trilinear_with_grad(
                            pw,
                            nx,
                            ny,
                            nz + 1,
                            px - 0.5,
                            py - 0.5,
                            pz,
                            dx,
                        )
                        .0;
                        [
                            (1.0 - flip_ratio) * pic[0] + flip_ratio * (p.vel[0] + pic[0] - old_u),
                            (1.0 - flip_ratio) * pic[1] + flip_ratio * (p.vel[1] + pic[1] - old_v),
                            (1.0 - flip_ratio) * pic[2] + flip_ratio * (p.vel[2] + pic[2] - old_w),
                        ]
                    } else {
                        pic
                    }
                } else {
                    pic
                };
                p.vel = new_vel;
                p.c = [grad_u, grad_v, grad_w];

                // Clamped RK2 advection in substeps so CFL <= 0.5 * dx.
                let speed = libm::sqrt(pic[0] * pic[0] + pic[1] * pic[1] + pic[2] * pic[2]);
                let substeps = ((speed * dt / (0.5 * dx)).ceil() as usize).clamp(1, 16);
                let sub_dt = dt / substeps as f64;
                let mut pos = p.pos;
                for _ in 0..substeps {
                    let gx = (pos[0] - origin[0]) / dx;
                    let gy = (pos[1] - origin[1]) / dx;
                    let gz = (pos[2] - origin[2]) / dx;
                    let v1 = sample_vel_fast(u, v, w, nx, ny, nz, gx, gy, gz);
                    let mx = (pos[0] + 0.5 * sub_dt * v1[0] - origin[0]) / dx;
                    let my = (pos[1] + 0.5 * sub_dt * v1[1] - origin[1]) / dx;
                    let mz = (pos[2] + 0.5 * sub_dt * v1[2] - origin[2]) / dx;
                    let v2 = sample_vel_fast(u, v, w, nx, ny, nz, mx, my, mz);
                    let prev_pos = pos;
                    pos[0] += sub_dt * v2[0];
                    pos[1] += sub_dt * v2[1];
                    pos[2] += sub_dt * v2[2];

                    // Resolve obstacle collisions by reverting penetrating step.
                    if point_in_obstacle(pos, obstacles, complex, dx) {
                        pos = prev_pos;
                        p.vel = [0.0; 3];
                        p.c = [[0.0; 3]; 3];
                        break;
                    }
                }

                // Resolve per-face domain boundaries.
                let open_exit = (bounds.min_x == GasBoundaryKind::Open && pos[0] < b_min[0])
                    || (bounds.max_x == GasBoundaryKind::Open && pos[0] > b_max[0])
                    || (bounds.min_y == GasBoundaryKind::Open && pos[1] < b_min[1])
                    || (bounds.max_y == GasBoundaryKind::Open && pos[1] > b_max[1])
                    || (bounds.min_z == GasBoundaryKind::Open && pos[2] < b_min[2])
                    || (bounds.max_z == GasBoundaryKind::Open && pos[2] > b_max[2]);
                if open_exit {
                    *alive = false;
                    continue;
                }

                if bounds.min_x == GasBoundaryKind::Closed && pos[0] < b_min[0] + eps {
                    pos[0] = b_min[0] + eps;
                    if p.vel[0] < 0.0 {
                        p.vel[0] = 0.0;
                    }
                }
                if bounds.max_x == GasBoundaryKind::Closed && pos[0] > b_max[0] - eps {
                    pos[0] = b_max[0] - eps;
                    if p.vel[0] > 0.0 {
                        p.vel[0] = 0.0;
                    }
                }
                if bounds.min_y == GasBoundaryKind::Closed && pos[1] < b_min[1] + eps {
                    pos[1] = b_min[1] + eps;
                    if p.vel[1] < 0.0 {
                        p.vel[1] = 0.0;
                    }
                }
                if bounds.max_y == GasBoundaryKind::Closed && pos[1] > b_max[1] - eps {
                    pos[1] = b_max[1] - eps;
                    if p.vel[1] > 0.0 {
                        p.vel[1] = 0.0;
                    }
                }
                if bounds.min_z == GasBoundaryKind::Closed && pos[2] < b_min[2] + eps {
                    pos[2] = b_min[2] + eps;
                    if p.vel[2] < 0.0 {
                        p.vel[2] = 0.0;
                    }
                }
                if bounds.max_z == GasBoundaryKind::Closed && pos[2] > b_max[2] - eps {
                    pos[2] = b_max[2] - eps;
                    if p.vel[2] > 0.0 {
                        p.vel[2] = 0.0;
                    }
                }
                p.pos = pos;
            }
        };

        if workers <= 1 {
            run_chunk(&mut self.particles, &mut keep);
        } else {
            std::thread::scope(|s| {
                let p_chunks = self.particles.chunks_mut(chunk_size);
                let k_chunks = keep.chunks_mut(chunk_size);
                for (pc, kc) in p_chunks.zip(k_chunks) {
                    s.spawn(move || run_chunk(pc, kc));
                }
            });
        }

        // Compact removed particles in order and validate finiteness.
        let mut write = 0usize;
        for (read, &is_alive) in keep.iter().enumerate().take(self.particles.len()) {
            if is_alive {
                let p = self.particles[read];
                if !p.pos.iter().all(|v| v.is_finite()) || !p.vel.iter().all(|v| v.is_finite()) {
                    return Err(unstable_err(frame, "non-finite particle after advection"));
                }
                self.particles[write] = p;
                write += 1;
            }
        }
        self.particles.truncate(write);
        Ok(())
    }

    /// Implicit position-only density projection pushing particles smoothly out of
    /// over-compressed cells (`cell_mass > 1.05 * rest_mass`) into less-dense fluid or air cells.
    /// Returns `true` if any particle was moved. Never modifies grid or particle velocities.
    fn regularize_positions(
        &mut self,
        obstacles: &[GasObstacle],
        complex: Option<&World>,
        threads: usize,
    ) -> bool {
        let nx = self.grid.nx;
        let ny = self.grid.ny;
        let nz = self.grid.nz;
        let dx = self.grid.dx;
        let origin = self.grid.origin;
        let b_min = self.domain.bounds[0];
        let b_max = self.domain.bounds[1];
        let bounds = self.domain.boundaries;
        let eps = dx * WALL_EPS_FRAC;
        let rest = self.rest_mass;
        let threshold = rest * 1.05;
        let stride = nx * ny;
        let cells = stride * nz;

        let mut any_moved = false;
        // Run up to 3 position-projection passes when severe compression exists.
        for _pass in 0..3 {
            self.rebuild_cell_mass(threads);
            let max_m = self.cell_mass.iter().copied().fold(0.0_f64, f64::max);
            if max_m <= threshold {
                break;
            }
            any_moved = true;

            // Classify current fluid cells for Dirichlet (AIR) vs Neumann (SOLID/closed).
            let mut ct = vec![CELL_AIR; cells];
            for (c, cell) in ct.iter_mut().enumerate().take(cells) {
                if self.grid.solid[c] != 0 {
                    *cell = CELL_SOLID;
                } else if self.cell_mass[c] > 0.05 * rest {
                    *cell = CELL_FLUID;
                }
            }

            // Build compression source `s[c] = max(0, mass/rest - 1.0)` on FLUID cells.
            let mut s = vec![0.0_f64; cells];
            for c in 0..cells {
                if ct[c] == CELL_FLUID {
                    let excess = (self.cell_mass[c] / rest - 1.0).max(0.0);
                    s[c] = excess.min(4.0);
                }
            }

            // Solve smoothed discrete Poisson equation `A q = s` via deterministic damped Jacobi
            // (fixed iteration count, strictly ascending slice writes -> bit-identical across threads).
            let open_min_x = bounds.min_x == GasBoundaryKind::Open;
            let open_max_x = bounds.max_x == GasBoundaryKind::Open;
            let open_min_y = bounds.min_y == GasBoundaryKind::Open;
            let open_max_y = bounds.max_y == GasBoundaryKind::Open;
            let open_min_z = bounds.min_z == GasBoundaryKind::Open;
            let open_max_z = bounds.max_z == GasBoundaryKind::Open;

            let mut diag = vec![0.0_f64; cells];
            parallel_write_slices(&mut diag, nz, stride, threads, |k, d_slice| {
                for j in 0..ny {
                    for i in 0..nx {
                        let c = i + nx * (j + ny * k);
                        if ct[c] != CELL_FLUID {
                            d_slice[i + nx * j] = 0.0;
                            continue;
                        }
                        let mut d = 0.0_f64;
                        if (i > 0 && ct[c - 1] != CELL_SOLID) || (i == 0 && open_min_x) {
                            d += 1.0;
                        }
                        if (i + 1 < nx && ct[c + 1] != CELL_SOLID) || (i + 1 == nx && open_max_x) {
                            d += 1.0;
                        }
                        if (j > 0 && ct[c - nx] != CELL_SOLID) || (j == 0 && open_min_y) {
                            d += 1.0;
                        }
                        if (j + 1 < ny && ct[c + nx] != CELL_SOLID) || (j + 1 == ny && open_max_y) {
                            d += 1.0;
                        }
                        if (k > 0 && ct[c - stride] != CELL_SOLID) || (k == 0 && open_min_z) {
                            d += 1.0;
                        }
                        if (k + 1 < nz && ct[c + stride] != CELL_SOLID)
                            || (k + 1 == nz && open_max_z)
                        {
                            d += 1.0;
                        }
                        d_slice[i + nx * j] = d;
                    }
                }
            });

            let mut q = vec![0.0_f64; cells];
            let mut q_next = vec![0.0_f64; cells];
            let omega = 0.8_f64;
            for _iter in 0..16 {
                let q_ref = &q;
                let diag_ref = &diag;
                let s_ref = &s;
                let ct_ref = &ct;
                parallel_write_slices(&mut q_next, nz, stride, threads, |k, o_slice| {
                    for j in 0..ny {
                        for i in 0..nx {
                            let c = i + nx * (j + ny * k);
                            let d = diag_ref[c];
                            if d <= 0.0 {
                                o_slice[i + nx * j] = 0.0;
                                continue;
                            }
                            let mut nbr = s_ref[c];
                            if i > 0 && ct_ref[c - 1] == CELL_FLUID {
                                nbr += q_ref[c - 1];
                            }
                            if i + 1 < nx && ct_ref[c + 1] == CELL_FLUID {
                                nbr += q_ref[c + 1];
                            }
                            if j > 0 && ct_ref[c - nx] == CELL_FLUID {
                                nbr += q_ref[c - nx];
                            }
                            if j + 1 < ny && ct_ref[c + nx] == CELL_FLUID {
                                nbr += q_ref[c + nx];
                            }
                            if k > 0 && ct_ref[c - stride] == CELL_FLUID {
                                nbr += q_ref[c - stride];
                            }
                            if k + 1 < nz && ct_ref[c + stride] == CELL_FLUID {
                                nbr += q_ref[c + stride];
                            }
                            let q_new = nbr / d;
                            o_slice[i + nx * j] = (1.0 - omega) * q_ref[c] + omega * q_new;
                        }
                    }
                });
                std::mem::swap(&mut q, &mut q_next);
            }

            let mut du = vec![0.0_f64; (nx + 1) * ny * nz];
            let mut dv = vec![0.0_f64; nx * (ny + 1) * nz];
            let mut dw = vec![0.0_f64; nx * ny * (nz + 1)];
            let max_disp = 0.45 * dx;

            parallel_write_slices(&mut du, nz, (nx + 1) * ny, threads, |k, u_slice| {
                for j in 0..ny {
                    for i in 1..nx {
                        let cl = (i - 1) + nx * (j + ny * k);
                        let cr = i + nx * (j + ny * k);
                        let tl = ct[cl];
                        let tr = ct[cr];
                        if (tl == CELL_FLUID || tr == CELL_FLUID)
                            && tl != CELL_SOLID
                            && tr != CELL_SOLID
                        {
                            let ql = if tl == CELL_FLUID { q[cl] } else { 0.0 };
                            let qr = if tr == CELL_FLUID { q[cr] } else { 0.0 };
                            u_slice[i + (nx + 1) * j] = ((ql - qr) * dx).clamp(-max_disp, max_disp);
                        }
                    }
                }
            });
            parallel_write_slices(&mut dv, nz, nx * (ny + 1), threads, |k, v_slice| {
                for j in 1..ny {
                    for i in 0..nx {
                        let cb = i + nx * ((j - 1) + ny * k);
                        let cf = i + nx * (j + ny * k);
                        let tb = ct[cb];
                        let tf = ct[cf];
                        if (tb == CELL_FLUID || tf == CELL_FLUID)
                            && tb != CELL_SOLID
                            && tf != CELL_SOLID
                        {
                            let qb = if tb == CELL_FLUID { q[cb] } else { 0.0 };
                            let qf = if tf == CELL_FLUID { q[cf] } else { 0.0 };
                            v_slice[i + nx * j] = ((qb - qf) * dx).clamp(-max_disp, max_disp);
                        }
                    }
                }
            });
            parallel_write_slices(&mut dw, nz + 1, stride, threads, |k, w_slice| {
                if k == 0 || k == nz {
                    return;
                }
                for j in 0..ny {
                    for i in 0..nx {
                        let cb = i + nx * (j + ny * (k - 1));
                        let ct_top = i + nx * (j + ny * k);
                        let tb = ct[cb];
                        let tt = ct[ct_top];
                        if (tb == CELL_FLUID || tt == CELL_FLUID)
                            && tb != CELL_SOLID
                            && tt != CELL_SOLID
                        {
                            let qb = if tb == CELL_FLUID { q[cb] } else { 0.0 };
                            let qt = if tt == CELL_FLUID { q[ct_top] } else { 0.0 };
                            w_slice[i + nx * j] = ((qb - qt) * dx).clamp(-max_disp, max_disp);
                        }
                    }
                }
            });

            let n = self.particles.len();
            let workers = threads.clamp(1, 64).min(n.max(1));
            let chunk_size = n.div_ceil(workers);
            let run_chunk = |p_slice: &mut [Particle]| {
                for p in p_slice.iter_mut() {
                    let gx = (p.pos[0] - origin[0]) / dx;
                    let gy = (p.pos[1] - origin[1]) / dx;
                    let gz = (p.pos[2] - origin[2]) / dx;
                    let d = sample_vel_fast(&du, &dv, &dw, nx, ny, nz, gx, gy, gz);
                    let mut cand = [
                        p.pos[0] + d[0].clamp(-max_disp, max_disp),
                        p.pos[1] + d[1].clamp(-max_disp, max_disp),
                        p.pos[2] + d[2].clamp(-max_disp, max_disp),
                    ];
                    for a in 0..3 {
                        cand[a] = cand[a].clamp(b_min[a] + eps, b_max[a] - eps);
                    }
                    if !point_in_obstacle(cand, obstacles, complex, dx) {
                        p.pos = cand;
                    }
                }
            };
            if workers <= 1 {
                run_chunk(&mut self.particles);
            } else {
                std::thread::scope(|sc| {
                    for pc in self.particles.chunks_mut(chunk_size) {
                        sc.spawn(move || run_chunk(pc));
                    }
                });
            }
        }
        any_moved
    }

    /// Serializes the full liquid solver state into the versioned `FLIQ` binary checkpoint format.
    pub fn snapshot(&self) -> Result<Vec<u8>> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&self.frame.to_le_bytes());
        payload.extend_from_slice(&(self.grid.nx as u32).to_le_bytes());
        payload.extend_from_slice(&(self.grid.ny as u32).to_le_bytes());
        payload.extend_from_slice(&(self.grid.nz as u32).to_le_bytes());
        payload.extend_from_slice(&self.grid.dx.to_le_bytes());
        payload.extend_from_slice(&(self.particles.len() as u32).to_le_bytes());
        for p in &self.particles {
            for v in p.pos {
                payload.extend_from_slice(&v.to_le_bytes());
            }
            for v in p.vel {
                payload.extend_from_slice(&v.to_le_bytes());
            }
            for row in &p.c {
                for v in row {
                    payload.extend_from_slice(&v.to_le_bytes());
                }
            }
        }
        payload.extend_from_slice(&(self.grid.pressure.len() as u32).to_le_bytes());
        for &pr in &self.grid.pressure {
            payload.extend_from_slice(&pr.to_le_bytes());
        }
        let digest = Sha256::digest(&payload);
        let mut out = Vec::with_capacity(48 + payload.len());
        out.extend_from_slice(LIQUID_CHECKPOINT_MAGIC);
        out.extend_from_slice(&LIQUID_CHECKPOINT_VERSION.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        out.extend_from_slice(&digest);
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// Restores a [`LiquidSolver`] from a verified `FLIQ` binary checkpoint.
    pub fn restore(id: impl Into<String>, domain: LiquidDomain, bytes: &[u8]) -> Result<Self> {
        let corrupt = |msg: &str| Error::new(Code::SimCacheCorrupt, "/checkpoint", msg);
        if bytes.len() < 48 {
            return Err(corrupt("liquid checkpoint truncated before header"));
        }
        if &bytes[0..4] != LIQUID_CHECKPOINT_MAGIC {
            return Err(corrupt("invalid liquid checkpoint magic bytes"));
        }
        let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if version != LIQUID_CHECKPOINT_VERSION {
            return Err(corrupt("unsupported liquid checkpoint version"));
        }
        let payload_len = u64::from_le_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        ]) as usize;
        if payload_len != bytes.len().saturating_sub(48) {
            return Err(corrupt("liquid checkpoint payload length mismatch"));
        }
        let payload = &bytes[48..];
        let actual = Sha256::digest(payload);
        if actual.as_slice() != &bytes[16..48] {
            return Err(corrupt("liquid checkpoint SHA-256 mismatch"));
        }

        let mut pos = 0usize;
        let read_u32 = |pos: &mut usize| -> Result<u32> {
            if *pos + 4 > payload.len() {
                return Err(corrupt("truncated liquid checkpoint u32"));
            }
            let b = &payload[*pos..*pos + 4];
            *pos += 4;
            Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        };
        let read_f64 = |pos: &mut usize| -> Result<f64> {
            if *pos + 8 > payload.len() {
                return Err(corrupt("truncated liquid checkpoint f64"));
            }
            let b = &payload[*pos..*pos + 8];
            *pos += 8;
            let v = f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
            if !v.is_finite() {
                return Err(corrupt("non-finite value in liquid checkpoint"));
            }
            Ok(v)
        };

        let frame = read_u32(&mut pos)?;
        let nx = read_u32(&mut pos)?;
        let ny = read_u32(&mut pos)?;
        let nz = read_u32(&mut pos)?;
        let dx = read_f64(&mut pos)?;
        let dims = domain.validate_checked("")?;
        if [nx, ny, nz] != dims || (dx - domain.voxel_size).abs() > 1e-12 {
            return Err(corrupt("liquid checkpoint grid dimensions mismatch"));
        }

        let pcount = read_u32(&mut pos)? as usize;
        let p_bytes = pcount
            .checked_mul(15 * 8)
            .ok_or_else(|| corrupt("liquid checkpoint particle count overflow"))?;
        if p_bytes > payload.len().saturating_sub(pos) {
            return Err(corrupt("liquid checkpoint particle data truncated"));
        }
        let mut particles = Vec::with_capacity(pcount);
        for _ in 0..pcount {
            let ppos = [
                read_f64(&mut pos)?,
                read_f64(&mut pos)?,
                read_f64(&mut pos)?,
            ];
            let vel = [
                read_f64(&mut pos)?,
                read_f64(&mut pos)?,
                read_f64(&mut pos)?,
            ];
            let c = [
                [
                    read_f64(&mut pos)?,
                    read_f64(&mut pos)?,
                    read_f64(&mut pos)?,
                ],
                [
                    read_f64(&mut pos)?,
                    read_f64(&mut pos)?,
                    read_f64(&mut pos)?,
                ],
                [
                    read_f64(&mut pos)?,
                    read_f64(&mut pos)?,
                    read_f64(&mut pos)?,
                ],
            ];
            particles.push(Particle { pos: ppos, vel, c });
        }

        let pr_count = read_u32(&mut pos)? as usize;
        let grid = MacGrid::new(
            dims,
            domain.voxel_size,
            domain.bounds[0],
            domain.boundaries,
            0.0,
        );
        let cells = grid.cell_count();
        if pr_count != cells {
            return Err(corrupt("liquid checkpoint pressure count mismatch"));
        }
        if pr_count
            .checked_mul(8)
            .is_none_or(|b| b > payload.len().saturating_sub(pos))
        {
            return Err(corrupt("liquid checkpoint pressure data truncated"));
        }
        let mut pressure = Vec::with_capacity(cells);
        for _ in 0..cells {
            pressure.push(read_f64(&mut pos)?);
        }
        if pos != payload.len() {
            return Err(corrupt("trailing bytes in liquid checkpoint"));
        }

        let mut solver = Self::new(id, domain)?;
        solver.frame = frame;
        solver.particles = particles;
        solver.grid.pressure = pressure;
        Ok(solver)
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn splat_trilinear_slab(
    num: &mut [f64],
    mut den: Option<&mut [f64]>,
    sx: usize,
    sy: usize,
    sz: usize,
    k_lo: usize,
    z_slices: usize,
    gx: f64,
    gy: f64,
    gz: f64,
    base_val: f64,
    dx: f64,
    c_row: [f64; 3],
    node_offset: [f64; 3],
    p_cell: [f64; 3],
) {
    let fx = gx.clamp(0.0, sx.saturating_sub(1) as f64);
    let fy = gy.clamp(0.0, sy.saturating_sub(1) as f64);
    let fz = gz.clamp(0.0, sz.saturating_sub(1) as f64);

    let i0 = (libm::floor(fx) as usize).min(sx.saturating_sub(1));
    let j0 = (libm::floor(fy) as usize).min(sy.saturating_sub(1));
    let k0 = (libm::floor(fz) as usize).min(sz.saturating_sub(1));
    let i1 = (i0 + 1).min(sx.saturating_sub(1));
    let j1 = (j0 + 1).min(sy.saturating_sub(1));
    let k1 = (k0 + 1).min(sz.saturating_sub(1));

    let tx = (fx - i0 as f64).clamp(0.0, 1.0);
    let ty = (fy - j0 as f64).clamp(0.0, 1.0);
    let tz = (fz - k0 as f64).clamp(0.0, 1.0);

    let xs = [(i0, 1.0 - tx), (i1, tx)];
    let ys = [(j0, 1.0 - ty), (j1, ty)];
    let ks = [(k0, 1.0 - tz), (k1, tz)];

    let stride = sx * sy;
    for &(k, wk) in &ks {
        if k < k_lo || k >= k_lo + z_slices {
            continue;
        }
        let dk_m = (k as f64 + node_offset[2] - p_cell[2]) * dx;
        let k_base = (k - k_lo) * stride;
        for &(j, wj) in &ys {
            let dj_m = (j as f64 + node_offset[1] - p_cell[1]) * dx;
            let row_base = k_base + sx * j;
            let wjk = wj * wk;
            for &(i, wi) in &xs {
                let w = wi * wjk;
                let di_m = (i as f64 + node_offset[0] - p_cell[0]) * dx;
                let aff = if den.is_some() {
                    base_val + c_row[0] * di_m + c_row[1] * dj_m + c_row[2] * dk_m
                } else {
                    base_val
                };
                let idx = row_base + i;
                num[idx] += w * aff;
                if let Some(d_buf) = den.as_deref_mut() {
                    d_buf[idx] += w;
                }
            }
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn sample_trilinear_with_grad(
    field: &[f64],
    sx: usize,
    sy: usize,
    sz: usize,
    gx: f64,
    gy: f64,
    gz: f64,
    dx: f64,
) -> (f64, [f64; 3]) {
    let fx = gx.clamp(0.0, sx.saturating_sub(1) as f64);
    let fy = gy.clamp(0.0, sy.saturating_sub(1) as f64);
    let fz = gz.clamp(0.0, sz.saturating_sub(1) as f64);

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

    let inv_dx = 1.0 / dx;
    let ddx_00 = (c100 - c000) * inv_dx;
    let ddx_10 = (c110 - c010) * inv_dx;
    let ddx_01 = (c101 - c001) * inv_dx;
    let ddx_11 = (c111 - c011) * inv_dx;
    let ddx =
        ((ddx_00 + (ddx_10 - ddx_00) * ty) * (1.0 - tz)) + ((ddx_01 + (ddx_11 - ddx_01) * ty) * tz);

    let ddy_0 = (c10 - c00) * inv_dx;
    let ddy_1 = (c11 - c01) * inv_dx;
    let ddy = ddy_0 + (ddy_1 - ddy_0) * tz;

    let ddz = (c1 - c0) * inv_dx;

    (val, [ddx, ddy, ddz])
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn sample_vel_fast(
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
    [
        sample_trilinear_val(u, nx + 1, ny, nz, px, py - 0.5, pz - 0.5),
        sample_trilinear_val(v, nx, ny + 1, nz, px - 0.5, py, pz - 0.5),
        sample_trilinear_val(w, nx, ny, nz + 1, px - 0.5, py - 0.5, pz),
    ]
}

#[inline]
fn sample_trilinear_val(
    field: &[f64],
    sx: usize,
    sy: usize,
    sz: usize,
    gx: f64,
    gy: f64,
    gz: f64,
) -> f64 {
    let fx = gx.clamp(0.0, sx.saturating_sub(1) as f64);
    let fy = gy.clamp(0.0, sy.saturating_sub(1) as f64);
    let fz = gz.clamp(0.0, sz.saturating_sub(1) as f64);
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
    let c00 = field[idx(i0, j0, k0)] + (field[idx(i1, j0, k0)] - field[idx(i0, j0, k0)]) * tx;
    let c10 = field[idx(i0, j1, k0)] + (field[idx(i1, j1, k0)] - field[idx(i0, j1, k0)]) * tx;
    let c01 = field[idx(i0, j0, k1)] + (field[idx(i1, j0, k1)] - field[idx(i0, j0, k1)]) * tx;
    let c11 = field[idx(i0, j1, k1)] + (field[idx(i1, j1, k1)] - field[idx(i0, j1, k1)]) * tx;
    let c0 = c00 + (c10 - c00) * ty;
    let c1 = c01 + (c11 - c01) * ty;
    c0 + (c1 - c0) * tz
}

fn mark_fluid_adjacent_faces(
    ct: &[u8],
    nx: usize,
    ny: usize,
    nz: usize,
    u_valid: &mut [u8],
    v_valid: &mut [u8],
    w_valid: &mut [u8],
) {
    let c_idx = |i: usize, j: usize, k: usize| i + nx * (j + ny * k);
    for k in 0..nz {
        for j in 0..ny {
            for i in 0..=nx {
                let l = i > 0 && ct[c_idx(i - 1, j, k)] == CELL_FLUID;
                let r = i < nx && ct[c_idx(i, j, k)] == CELL_FLUID;
                if l || r {
                    u_valid[i + (nx + 1) * (j + ny * k)] = 1;
                }
            }
        }
    }
    for k in 0..nz {
        for j in 0..=ny {
            for i in 0..nx {
                let b = j > 0 && ct[c_idx(i, j - 1, k)] == CELL_FLUID;
                let f = j < ny && ct[c_idx(i, j, k)] == CELL_FLUID;
                if b || f {
                    v_valid[i + nx * (j + (ny + 1) * k)] = 1;
                }
            }
        }
    }
    for k in 0..=nz {
        for j in 0..ny {
            for i in 0..nx {
                let bt = k > 0 && ct[c_idx(i, j, k - 1)] == CELL_FLUID;
                let tp = k < nz && ct[c_idx(i, j, k)] == CELL_FLUID;
                if bt || tp {
                    w_valid[i + nx * (j + ny * k)] = 1;
                }
            }
        }
    }
}

/// One deterministic 6-neighbor extrapolation pass from valid faces into adjacent invalid faces.
fn extrapolate_faces_one_ring(field: &mut [f64], valid: &[u8], sx: usize, sy: usize, sz: usize) {
    let src = field.to_vec();
    let stride = sx * sy;
    for k in 0..sz {
        for j in 0..sy {
            for i in 0..sx {
                let idx = i + sx * j + k * stride;
                if valid[idx] != 0 {
                    continue;
                }
                let mut sum = 0.0_f64;
                let mut cnt = 0.0_f64;
                if i > 0 && valid[idx - 1] != 0 {
                    sum += src[idx - 1];
                    cnt += 1.0;
                }
                if i + 1 < sx && valid[idx + 1] != 0 {
                    sum += src[idx + 1];
                    cnt += 1.0;
                }
                if j > 0 && valid[idx - sx] != 0 {
                    sum += src[idx - sx];
                    cnt += 1.0;
                }
                if j + 1 < sy && valid[idx + sx] != 0 {
                    sum += src[idx + sx];
                    cnt += 1.0;
                }
                if k > 0 && valid[idx - stride] != 0 {
                    sum += src[idx - stride];
                    cnt += 1.0;
                }
                if k + 1 < sz && valid[idx + stride] != 0 {
                    sum += src[idx + stride];
                    cnt += 1.0;
                }
                if cnt > 0.0 {
                    field[idx] = sum / cnt;
                }
            }
        }
    }
}

fn point_in_obstacle(
    p: [f64; 3],
    obstacles: &[GasObstacle],
    complex: Option<&World>,
    dx: f64,
) -> bool {
    for obs in obstacles {
        if obs.contains_analytic(p) {
            return true;
        }
    }
    if let Some(world) = complex {
        if let Ok(Some(pt)) = world.closest_point(p, dx * 0.5, &Filter::default()) {
            if pt.distance == 0.0 {
                return true;
            }
        }
    }
    false
}

fn unstable_err(frame: u32, reason: &str) -> Error {
    Error::new(
        Code::FluidUnstable,
        format!("/frame/{frame}"),
        format!("fluid solver became unstable at frame {frame}: {reason}"),
    )
    .hint("reduce timestep (increase fps) or increase max_pressure_iterations")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gas::{GasObstacle, GasObstacleShape};
    use formora_core::gas::GasBoundaries;
    use formora_core::liquid::{LiquidInitialShape, LiquidSphere};

    fn small_domain() -> LiquidDomain {
        LiquidDomain {
            bounds: [[0.0, 0.0, 0.0], [1.0, 0.5, 0.5]],
            voxel_size: 0.125,
            boundaries: GasBoundaries::default(),
            initial: vec![LiquidInitialShape::Box([
                [0.0, 0.0, 0.0],
                [0.375, 0.5, 0.375],
            ])],
            particles_per_axis: 2,
            flip_ratio: 0.0,
            pressure_tolerance: 5e-4,
            max_pressure_iterations: 500,
        }
    }

    #[test]
    fn snapshot_restore_is_bit_identical() {
        let mut s1 = LiquidSolver::new("tank", small_domain()).unwrap();
        for _ in 0..3 {
            s1.step_frame(1.0 / 60.0, [0.0, 0.0, -9.81], &[], None, 1)
                .unwrap();
        }
        let cp = s1.snapshot().unwrap();
        let mut s2 = LiquidSolver::restore("tank", small_domain(), &cp).unwrap();
        let o1 = s1
            .step_frame(1.0 / 60.0, [0.0, 0.0, -9.81], &[], None, 1)
            .unwrap();
        let o2 = s2
            .step_frame(1.0 / 60.0, [0.0, 0.0, -9.81], &[], None, 1)
            .unwrap();
        assert_eq!(o1.points, o2.points);
        assert_eq!(o1.mesh, o2.mesh);
        assert_eq!(o1.stats, o2.stats);
    }

    #[test]
    fn unstable_solver_returns_fluid_unstable_naming_frame() {
        let mut s = LiquidSolver::new("tank", small_domain()).unwrap();
        s.particles[0].vel[0] = 1e9;
        let err = s
            .step_frame(1.0 / 60.0, [0.0, 0.0, -9.81], &[], None, 1)
            .unwrap_err();
        assert_eq!(err.code, Code::FluidUnstable);
        assert!(
            err.message.contains("frame 1"),
            "expected frame 1 in error: {}",
            err.message
        );
    }

    #[test]
    fn sphere_initial_shape_and_static_obstacle_exclude_particles() {
        let domain = LiquidDomain {
            bounds: [[-0.5, -0.5, 0.0], [0.5, 0.5, 0.5]],
            voxel_size: 0.1,
            boundaries: GasBoundaries::default(),
            initial: vec![LiquidInitialShape::Sphere(LiquidSphere {
                center: [0.0, 0.0, 0.25],
                radius: 0.2,
            })],
            particles_per_axis: 2,
            flip_ratio: 0.0,
            pressure_tolerance: 5e-4,
            max_pressure_iterations: 500,
        };
        let obstacle = GasObstacle {
            position: [0.0, 0.0, 0.1],
            rotation: [0.0, 0.0, 0.0, 1.0],
            linear_velocity: [0.0; 3],
            shape: GasObstacleShape::Box {
                half_extents: [0.4, 0.4, 0.05],
            },
        };
        let mut solver = LiquidSolver::new("drop", domain).unwrap();
        assert!(!solver.particles.is_empty());
        for _ in 0..5 {
            let out = solver
                .step_frame(1.0 / 60.0, [0.0, 0.0, -9.81], &[obstacle.clone()], None, 1)
                .unwrap();
            assert!(out.stats.closed);
            assert!(out.stats.max_divergence < 0.001);
        }
    }
}
