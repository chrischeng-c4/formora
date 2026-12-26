//! Incompressible Eulerian gas solver (smoke and fire) on a staggered MAC grid.
//! See `docs/gas-smoke-fire.md`.
pub mod advect;
pub mod mac_grid;
pub mod ops;
pub mod pressure;

use crate::{BodyKind, Filter, Shape, World, WorldDesc};
use formora_core::error::{Code, Error};
use formora_core::gas::{GasDomain, GasFrameStats, GasInflow, MAX_GAS_SPEED};
use formora_core::operation::Result;
use formora_core::sim_cache::VoxelGridSample;
use glam::{DQuat, DVec3};
use mac_grid::{MacGrid, parallel_slices, parallel_write_slices};
use sha2::{Digest, Sha256};

/// Magic bytes for binary gas solver checkpoints (`FGAS`).
pub const GAS_CHECKPOINT_MAGIC: &[u8; 4] = b"FGAS";
/// Current binary gas checkpoint format version.
pub const GAS_CHECKPOINT_VERSION: u32 = 1;

/// Static or kinematic obstacle extracted from `0.5-01` physics colliders.
#[derive(Debug, Clone)]
pub struct GasObstacle {
    pub position: [f64; 3],
    pub rotation: [f64; 4],
    pub linear_velocity: [f64; 3],
    pub shape: GasObstacleShape,
}

#[derive(Debug, Clone)]
pub enum GasObstacleShape {
    Sphere { radius: f64 },
    Box { half_extents: [f64; 3] },
    Capsule { radius: f64, half_height: f64 },
    Cylinder { radius: f64, half_height: f64 },
    Complex,
}

impl GasObstacle {
    /// Returns true if world-space point `p` lies inside this analytic obstacle shape.
    pub(crate) fn contains_analytic(&self, p: [f64; 3]) -> bool {
        let q = DQuat::from_xyzw(
            self.rotation[0],
            self.rotation[1],
            self.rotation[2],
            self.rotation[3],
        );
        let inv_q = if q.is_finite() && q.length_squared() > 0.0 {
            q.normalize().conjugate()
        } else {
            DQuat::IDENTITY
        };
        let local = inv_q * (DVec3::from_array(p) - DVec3::from_array(self.position));
        match self.shape {
            GasObstacleShape::Sphere { radius } => local.length_squared() <= radius * radius,
            GasObstacleShape::Box { half_extents } => {
                local.x.abs() <= half_extents[0]
                    && local.y.abs() <= half_extents[1]
                    && local.z.abs() <= half_extents[2]
            }
            GasObstacleShape::Capsule {
                radius,
                half_height,
            } => {
                let cz = local.z.clamp(-half_height, half_height);
                let dz = local.z - cz;
                local.x * local.x + local.y * local.y + dz * dz <= radius * radius
            }
            GasObstacleShape::Cylinder {
                radius,
                half_height,
            } => {
                local.z.abs() <= half_height
                    && local.x * local.x + local.y * local.y <= radius * radius
            }
            GasObstacleShape::Complex => false,
        }
    }
}

/// Extracts non-sensor `static` and `kinematic` obstacle colliders from a physics [`WorldDesc`].
/// Dynamic bodies are intentionally excluded per `#170`.
pub fn extract_obstacles(desc: &WorldDesc) -> Result<(Vec<GasObstacle>, Option<World>)> {
    let mut analytic = Vec::new();
    let mut complex_bodies = Vec::new();
    for body in &desc.bodies {
        if !body.enabled || body.kind == BodyKind::Dynamic {
            continue;
        }
        let body_pos = DVec3::from_array(body.position);
        let body_rot = DQuat::from_xyzw(
            body.rotation[0],
            body.rotation[1],
            body.rotation[2],
            body.rotation[3],
        );
        let body_rot = if body_rot.is_finite() && body_rot.length_squared() > 0.0 {
            body_rot.normalize()
        } else {
            DQuat::IDENTITY
        };
        let mut needs_complex = false;
        for col in &body.colliders {
            if col.sensor {
                continue;
            }
            let world_pos = body_pos + body_rot * DVec3::from_array(col.position);
            let local_rot = DQuat::from_xyzw(
                col.rotation[0],
                col.rotation[1],
                col.rotation[2],
                col.rotation[3],
            );
            let local_rot = if local_rot.is_finite() && local_rot.length_squared() > 0.0 {
                local_rot.normalize()
            } else {
                DQuat::IDENTITY
            };
            let world_rot = (body_rot * local_rot).normalize();
            let shape = match col.shape {
                Shape::Sphere { radius } => GasObstacleShape::Sphere { radius },
                Shape::Box { half_extents } => GasObstacleShape::Box { half_extents },
                Shape::Capsule {
                    radius,
                    half_height,
                } => GasObstacleShape::Capsule {
                    radius,
                    half_height,
                },
                Shape::Cylinder {
                    radius,
                    half_height,
                } => GasObstacleShape::Cylinder {
                    radius,
                    half_height,
                },
                Shape::ConvexHull { .. } | Shape::Trimesh { .. } => {
                    needs_complex = true;
                    continue;
                }
            };
            analytic.push(GasObstacle {
                position: world_pos.to_array(),
                rotation: world_rot.to_array(),
                linear_velocity: body.linear_velocity,
                shape,
            });
        }
        if needs_complex {
            complex_bodies.push(body.clone());
        }
    }
    let complex_world = if complex_bodies.is_empty() {
        None
    } else {
        let mut cdesc = WorldDesc {
            settings: desc.settings.clone(),
            bodies: complex_bodies,
            joints: Vec::new(),
            fields: Vec::new(),
        };
        cdesc.settings.substeps = 1;
        Some(World::new(&cdesc).map_err(super::cache::to_core_error)?)
    };
    Ok((analytic, complex_world))
}

/// Complete stateful gas solver for a single domain.
#[derive(Debug, Clone)]
pub struct GasSolver {
    pub id: String,
    pub domain: GasDomain,
    pub grid: MacGrid,
    pub frame: u32,
}

impl GasSolver {
    /// Validates domain dimensions before allocating the MAC grid and seeds `initial` regions.
    pub fn new(id: impl Into<String>, domain: GasDomain) -> Result<Self> {
        let dims = domain.validate_checked("")?;
        let mut grid = MacGrid::new(
            dims,
            domain.voxel_size,
            domain.bounds[0],
            domain.boundaries,
            domain.ambient_temperature,
        );
        // Seed one-time initial regions before frame 1.
        for blob in &domain.initial {
            apply_inflow_to_grid(&mut grid, blob);
        }
        Ok(Self {
            id: id.into(),
            domain,
            grid,
            frame: 0,
        })
    }

    /// Voxelizes static & kinematic obstacles into `grid.solid` and zeroes scalars inside them.
    pub fn voxelize_obstacles(&mut self, obstacles: &[GasObstacle], complex: Option<&World>) {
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
        self.grid.clear_inside_solids();
    }

    /// Advances the simulation by one frame of duration `dt` seconds using `threads` workers.
    ///
    /// Returns [`GasFrameStats`] with `max_speed` and `max_divergence` after pressure projection.
    /// Aborts with `fluid.unstable` on any non-finite value or velocity blowup.
    pub fn step_frame(
        &mut self,
        dt: f64,
        obstacles: &[GasObstacle],
        complex: Option<&World>,
        threads: usize,
    ) -> Result<GasFrameStats> {
        let next_frame = self.frame + 1;
        if !dt.is_finite() || dt <= 0.0 {
            return Err(Error::new(
                Code::FluidUnstable,
                format!("/frame/{next_frame}"),
                format!("invalid timestep dt={dt} at frame {next_frame}"),
            ));
        }
        let workers = threads.clamp(1, 64);

        // 1. Voxelize obstacles (static and kinematic colliders).
        self.voxelize_obstacles(obstacles, complex);

        // 2. Advect velocities and scalars (clamped MacCormack BFECC).
        let nx = self.grid.nx;
        let ny = self.grid.ny;
        let nz = self.grid.nz;
        let dx = self.grid.dx;
        let amb = self.domain.ambient_temperature;

        let (new_u, new_v, new_w) = advect::advect_velocity_maccormack(
            &self.grid.u,
            &self.grid.v,
            &self.grid.w,
            nx,
            ny,
            nz,
            dx,
            dt,
            workers,
        );
        let all_closed = self.grid.boundaries.min_x == formora_core::gas::GasBoundaryKind::Closed
            && self.grid.boundaries.max_x == formora_core::gas::GasBoundaryKind::Closed
            && self.grid.boundaries.min_y == formora_core::gas::GasBoundaryKind::Closed
            && self.grid.boundaries.max_y == formora_core::gas::GasBoundaryKind::Closed
            && self.grid.boundaries.min_z == formora_core::gas::GasBoundaryKind::Closed
            && self.grid.boundaries.max_z == formora_core::gas::GasBoundaryKind::Closed;
        let pre_advect_mass = if all_closed {
            sum_fluid_deterministic(&self.grid.density, &self.grid.solid, nx, ny, nz, workers)
        } else {
            0.0
        };

        let mut new_density = advect::advect_scalar_maccormack(
            &self.grid.density,
            &self.grid.solid,
            &self.grid.u,
            &self.grid.v,
            &self.grid.w,
            nx,
            ny,
            nz,
            dx,
            dt,
            true,
            0.0,
            workers,
        );
        // Conservative closed-domain mass preservation (Lentine et al. 2011): when all 6 faces
        // are closed, pure advection cannot lose or create mass across boundaries.
        if all_closed && pre_advect_mass > 0.0 {
            let post_advect_mass =
                sum_fluid_deterministic(&new_density, &self.grid.solid, nx, ny, nz, workers);
            if post_advect_mass > 0.0 && post_advect_mass.is_finite() {
                let factor = (pre_advect_mass / post_advect_mass).clamp(0.5, 2.0);
                if factor.is_finite() {
                    let solid = &self.grid.solid;
                    let stride = nx * ny;
                    parallel_write_slices(&mut new_density, nz, stride, workers, |k, slice| {
                        let base = k * stride;
                        for local in 0..stride {
                            if solid[base + local] == 0 {
                                slice[local] *= factor;
                            } else {
                                slice[local] = 0.0;
                            }
                        }
                    });
                }
            }
        }
        let new_temperature = advect::advect_scalar_maccormack(
            &self.grid.temperature,
            &self.grid.solid,
            &self.grid.u,
            &self.grid.v,
            &self.grid.w,
            nx,
            ny,
            nz,
            dx,
            dt,
            true,
            amb,
            workers,
        );
        let new_fuel = advect::advect_scalar_maccormack(
            &self.grid.fuel,
            &self.grid.solid,
            &self.grid.u,
            &self.grid.v,
            &self.grid.w,
            nx,
            ny,
            nz,
            dx,
            dt,
            true,
            0.0,
            workers,
        );
        let new_flame = advect::advect_scalar_maccormack(
            &self.grid.flame,
            &self.grid.solid,
            &self.grid.u,
            &self.grid.v,
            &self.grid.w,
            nx,
            ny,
            nz,
            dx,
            dt,
            true,
            0.0,
            workers,
        );

        self.grid.u = new_u;
        self.grid.v = new_v;
        self.grid.w = new_w;
        self.grid.density = new_density;
        self.grid.temperature = new_temperature;
        self.grid.fuel = new_fuel;
        self.grid.flame = new_flame;

        // 3. Apply continuous inflows (respecting obstacles).
        for inflow in &self.domain.inflows {
            apply_inflow_to_grid(&mut self.grid, inflow);
        }

        // 4. Combustion (fuel -> heat + smoke + flame) & dissipation/cooling.
        let burn_frac = if self.domain.combustion_rate > 0.0 {
            1.0 - libm::exp(-self.domain.combustion_rate * dt)
        } else {
            0.0
        };
        let dens_decay = if self.domain.dissipation > 0.0 {
            libm::exp(-self.domain.dissipation * dt)
        } else {
            1.0
        };
        let temp_decay = if self.domain.temperature_cooling > 0.0 {
            libm::exp(-self.domain.temperature_cooling * dt)
        } else {
            1.0
        };
        let flame_decay = if self.domain.flame_decay > 0.0 {
            libm::exp(-self.domain.flame_decay * dt)
        } else {
            1.0
        };
        let ig_t = self.domain.ignition_temperature;
        let t_gain = self.domain.burn_temperature_gain;
        let s_gain = self.domain.burn_smoke_gain;
        let f_gain = self.domain.burn_flame_gain;
        let cells = self.grid.cell_count();
        for c in 0..cells {
            if self.grid.solid[c] != 0 {
                self.grid.density[c] = 0.0;
                self.grid.fuel[c] = 0.0;
                self.grid.flame[c] = 0.0;
                self.grid.temperature[c] = amb;
                continue;
            }
            if burn_frac > 0.0 && self.grid.fuel[c] > 0.0 && self.grid.temperature[c] >= ig_t {
                let burned = self.grid.fuel[c] * burn_frac;
                self.grid.fuel[c] = (self.grid.fuel[c] - burned).max(0.0);
                self.grid.temperature[c] += burned * t_gain;
                self.grid.density[c] += burned * s_gain;
                self.grid.flame[c] += burned * f_gain;
            }
            self.grid.density[c] = (self.grid.density[c] * dens_decay).max(0.0);
            self.grid.flame[c] = (self.grid.flame[c] * flame_decay).max(0.0);
            if temp_decay < 1.0 {
                self.grid.temperature[c] = amb + (self.grid.temperature[c] - amb) * temp_decay;
            }
        }

        // 5. Boussinesq buoyancy force on staggered Z faces.
        let alpha = self.domain.buoyancy_alpha;
        let beta = self.domain.buoyancy_beta;
        if alpha != 0.0 || beta != 0.0 {
            let density = &self.grid.density;
            let temperature = &self.grid.temperature;
            let solid = &self.grid.solid;
            let w_stride = nx * ny;
            parallel_write_slices(&mut self.grid.w, nz + 1, w_stride, workers, |k, w_slice| {
                if k == 0 || k == nz {
                    return;
                }
                for j in 0..ny {
                    for i in 0..nx {
                        let c_b = i + nx * (j + ny * (k - 1));
                        let c_t = i + nx * (j + ny * k);
                        if solid[c_b] != 0 || solid[c_t] != 0 {
                            continue;
                        }
                        let d_avg = 0.5 * (density[c_b] + density[c_t]);
                        let t_avg = 0.5 * (temperature[c_b] + temperature[c_t]);
                        let acc_z = -alpha * d_avg + beta * (t_avg - amb);
                        w_slice[i + nx * j] += dt * acc_z;
                    }
                }
            });
        }

        // 6. Vorticity confinement.
        if self.domain.vorticity > 0.0 {
            apply_vorticity_confinement(&mut self.grid, self.domain.vorticity, dt, workers);
        }

        // 7. Re-enforce obstacle zero density and check for blowup before projection.
        self.grid.clear_inside_solids();
        let pre_speed = self.grid.max_speed(workers);
        if !pre_speed.is_finite() || pre_speed > MAX_GAS_SPEED {
            return Err(Error::new(
                Code::FluidUnstable,
                format!("/frame/{next_frame}"),
                format!("fluid velocity unstable at frame {next_frame} (max_speed={pre_speed})"),
            )
            .hint("increase fps or reduce buoyancy/inflow velocity"));
        }

        // 8. Pressure projection (LAST velocity step so stored frame is strictly divergence-free).
        let max_divergence = pressure::project_pressure(
            &mut self.grid,
            self.domain.pressure_tolerance,
            self.domain.max_pressure_iterations,
            workers,
            next_frame,
        )?;
        let max_speed = self.grid.max_speed(workers);
        if !max_speed.is_finite() || max_speed > MAX_GAS_SPEED {
            return Err(Error::new(
                Code::FluidUnstable,
                format!("/frame/{next_frame}"),
                format!("fluid velocity unstable after projection at frame {next_frame} (max_speed={max_speed})"),
            )
            .hint("increase fps or reduce buoyancy/inflow velocity"));
        }
        // Check scalars for NaN/Inf.
        if !all_finite(&self.grid.density, workers)
            || !all_finite(&self.grid.temperature, workers)
            || !all_finite(&self.grid.flame, workers)
            || !all_finite(&self.grid.fuel, workers)
        {
            return Err(Error::new(
                Code::FluidUnstable,
                format!("/frame/{next_frame}"),
                format!("non-finite scalar field at frame {next_frame}"),
            ));
        }

        self.frame = next_frame;
        Ok(GasFrameStats {
            max_speed,
            max_divergence,
        })
    }

    /// Exports one scalar channel (`"density"`, `"temperature"`, or `"flame"`) as `f32` voxels.
    pub fn export_channel(&self, channel: &str) -> VoxelGridSample {
        let src = match channel {
            "density" => &self.grid.density,
            "temperature" => &self.grid.temperature,
            "flame" => &self.grid.flame,
            _ => &self.grid.density,
        };
        let values = src
            .iter()
            .zip(self.grid.solid.iter())
            .map(|(&v, &s)| {
                if s != 0 && channel != "temperature" {
                    0.0_f32
                } else {
                    v as f32
                }
            })
            .collect();
        VoxelGridSample {
            dims: [
                self.grid.nx as u32,
                self.grid.ny as u32,
                self.grid.nz as u32,
            ],
            voxel_size: self.grid.dx,
            origin: self.grid.origin,
            channel: channel.to_owned(),
            values,
        }
    }

    /// Encodes complete solver state into a SHA-256 checksummed binary `FGAS` checkpoint.
    pub fn snapshot(&self) -> Result<Vec<u8>> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&self.frame.to_le_bytes());
        payload.extend_from_slice(&(self.grid.nx as u32).to_le_bytes());
        payload.extend_from_slice(&(self.grid.ny as u32).to_le_bytes());
        payload.extend_from_slice(&(self.grid.nz as u32).to_le_bytes());
        payload.extend_from_slice(&self.grid.dx.to_le_bytes());
        for c in self.grid.origin {
            payload.extend_from_slice(&c.to_le_bytes());
        }
        for slice in [
            self.grid.density.as_slice(),
            self.grid.temperature.as_slice(),
            self.grid.fuel.as_slice(),
            self.grid.flame.as_slice(),
            self.grid.pressure.as_slice(),
            self.grid.u.as_slice(),
            self.grid.v.as_slice(),
            self.grid.w.as_slice(),
        ] {
            for &val in slice {
                payload.extend_from_slice(&val.to_le_bytes());
            }
        }
        let hash = Sha256::digest(&payload);
        let mut out = Vec::with_capacity(4 + 4 + 8 + 32 + payload.len());
        out.extend_from_slice(GAS_CHECKPOINT_MAGIC);
        out.extend_from_slice(&GAS_CHECKPOINT_VERSION.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        out.extend_from_slice(&hash);
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// Restores a solver from a binary `FGAS` checkpoint.
    pub fn restore(id: impl Into<String>, domain: GasDomain, bytes: &[u8]) -> Result<Self> {
        let corrupt = |msg: &str| {
            Error::new(Code::SimCacheCorrupt, "/checkpoint", msg)
                .hint("re-bake with sim.bake --overwrite true")
        };
        if bytes.len() < 48 {
            return Err(corrupt("gas checkpoint truncated before header"));
        }
        if &bytes[0..4] != GAS_CHECKPOINT_MAGIC {
            return Err(corrupt("invalid gas checkpoint magic"));
        }
        let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if version != GAS_CHECKPOINT_VERSION {
            return Err(corrupt("unsupported gas checkpoint version"));
        }
        let payload_len = u64::from_le_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        ]) as usize;
        let payload = &bytes[48..];
        if payload_len != payload.len() {
            return Err(corrupt("gas checkpoint payload length mismatch"));
        }
        let hash = Sha256::digest(payload);
        if hash.as_slice() != &bytes[16..48] {
            return Err(corrupt("gas checkpoint SHA-256 mismatch"));
        }

        let mut solver = Self::new(id, domain)?;
        let nx = solver.grid.nx;
        let ny = solver.grid.ny;
        let nz = solver.grid.nz;
        let cells = nx * ny * nz;
        let u_len = (nx + 1) * ny * nz;
        let v_len = nx * (ny + 1) * nz;
        let w_len = nx * ny * (nz + 1);
        let expected_f64s = 5 * cells + u_len + v_len + w_len;
        let expected_bytes = 4 + 12 + 8 + 24 + expected_f64s * 8;
        if payload.len() != expected_bytes {
            return Err(corrupt("gas checkpoint size does not match domain grid"));
        }

        let mut pos = 0usize;
        let read_u32 = |p: &mut usize| -> u32 {
            let v = u32::from_le_bytes([
                payload[*p],
                payload[*p + 1],
                payload[*p + 2],
                payload[*p + 3],
            ]);
            *p += 4;
            v
        };
        let read_f64 = |p: &mut usize| -> f64 {
            let v = f64::from_le_bytes([
                payload[*p],
                payload[*p + 1],
                payload[*p + 2],
                payload[*p + 3],
                payload[*p + 4],
                payload[*p + 5],
                payload[*p + 6],
                payload[*p + 7],
            ]);
            *p += 8;
            v
        };
        solver.frame = read_u32(&mut pos);
        let cp_nx = read_u32(&mut pos) as usize;
        let cp_ny = read_u32(&mut pos) as usize;
        let cp_nz = read_u32(&mut pos) as usize;
        let _cp_dx = read_f64(&mut pos);
        let _cp_ox = read_f64(&mut pos);
        let _cp_oy = read_f64(&mut pos);
        let _cp_oz = read_f64(&mut pos);
        if (cp_nx, cp_ny, cp_nz) != (nx, ny, nz) {
            return Err(corrupt("gas checkpoint grid dimensions mismatch"));
        }
        for dst in [
            &mut solver.grid.density,
            &mut solver.grid.temperature,
            &mut solver.grid.fuel,
            &mut solver.grid.flame,
            &mut solver.grid.pressure,
            &mut solver.grid.u,
            &mut solver.grid.v,
            &mut solver.grid.w,
        ] {
            for slot in dst.iter_mut() {
                let val = read_f64(&mut pos);
                if !val.is_finite() {
                    return Err(corrupt("non-finite value in gas checkpoint"));
                }
                *slot = val;
            }
        }
        Ok(solver)
    }
}

fn apply_inflow_to_grid(grid: &mut MacGrid, inflow: &GasInflow) {
    let nx = grid.nx;
    let ny = grid.ny;
    let nz = grid.nz;
    let dx = grid.dx;
    let origin = grid.origin;
    let pos = inflow.position;

    for k in 0..nz {
        for j in 0..ny {
            for i in 0..nx {
                let c = grid.cell_idx(i, j, k);
                if grid.solid[c] != 0 {
                    continue;
                }
                let cx = origin[0] + (i as f64 + 0.5) * dx;
                let cy = origin[1] + (j as f64 + 0.5) * dx;
                let cz = origin[2] + (k as f64 + 0.5) * dx;
                if inflow
                    .shape
                    .contains_offset(cx - pos[0], cy - pos[1], cz - pos[2])
                {
                    if inflow.density > 0.0 {
                        grid.density[c] = grid.density[c].max(inflow.density);
                    }
                    if inflow.temperature > 0.0 {
                        grid.temperature[c] = grid.temperature[c].max(inflow.temperature);
                    }
                    if inflow.fuel > 0.0 {
                        grid.fuel[c] = grid.fuel[c].max(inflow.fuel);
                    }
                    if inflow.velocity[0] != 0.0 {
                        let u0 = grid.u_idx(i, j, k);
                        let u1 = grid.u_idx(i + 1, j, k);
                        grid.u[u0] = inflow.velocity[0];
                        grid.u[u1] = inflow.velocity[0];
                    }
                    if inflow.velocity[1] != 0.0 {
                        let v0 = grid.v_idx(i, j, k);
                        let v1 = grid.v_idx(i, j + 1, k);
                        grid.v[v0] = inflow.velocity[1];
                        grid.v[v1] = inflow.velocity[1];
                    }
                    if inflow.velocity[2] != 0.0 {
                        let w0 = grid.w_idx(i, j, k);
                        let w1 = grid.w_idx(i, j, k + 1);
                        grid.w[w0] = inflow.velocity[2];
                        grid.w[w1] = inflow.velocity[2];
                    }
                }
            }
        }
    }
}

fn apply_vorticity_confinement(grid: &mut MacGrid, eps: f64, dt: f64, threads: usize) {
    let nx = grid.nx;
    let ny = grid.ny;
    let nz = grid.nz;
    if nx < 3 || ny < 3 || nz < 3 {
        return;
    }
    let dx = grid.dx;
    let inv_2dx = 0.5 / dx;
    let stride = nx * ny;
    let cells = stride * nz;

    // Cell-centered velocity field.
    let mut uc = vec![[0.0_f64; 3]; cells];
    let u = &grid.u;
    let v = &grid.v;
    let w = &grid.w;
    parallel_write_slices(&mut uc, nz, stride, threads, |k, slice| {
        for j in 0..ny {
            for i in 0..nx {
                let ux =
                    0.5 * (u[i + (nx + 1) * (j + ny * k)] + u[i + 1 + (nx + 1) * (j + ny * k)]);
                let vy =
                    0.5 * (v[i + nx * (j + (ny + 1) * k)] + v[i + nx * (j + 1 + (ny + 1) * k)]);
                let wz = 0.5 * (w[i + nx * (j + ny * k)] + w[i + nx * (j + ny * (k + 1))]);
                slice[i + nx * j] = [ux, vy, wz];
            }
        }
    });

    // Curl omega and magnitude |omega|.
    let mut omega = vec![[0.0_f64; 3]; cells];
    let mut mag = vec![0.0_f64; cells];
    parallel_write_slices(&mut omega, nz, stride, threads, |k, slice| {
        if k == 0 || k + 1 == nz {
            return;
        }
        for j in 1..(ny - 1) {
            for i in 1..(nx - 1) {
                let c = i + nx * (j + ny * k);
                let dw_dy = (uc[c + nx][2] - uc[c - nx][2]) * inv_2dx;
                let dv_dz = (uc[c + stride][1] - uc[c - stride][1]) * inv_2dx;
                let du_dz = (uc[c + stride][0] - uc[c - stride][0]) * inv_2dx;
                let dw_dx = (uc[c + 1][2] - uc[c - 1][2]) * inv_2dx;
                let dv_dx = (uc[c + 1][1] - uc[c - 1][1]) * inv_2dx;
                let du_dy = (uc[c + nx][0] - uc[c - nx][0]) * inv_2dx;
                slice[i + nx * j] = [dw_dy - dv_dz, du_dz - dw_dx, dv_dx - du_dy];
            }
        }
    });
    parallel_write_slices(&mut mag, nz, stride, threads, |k, slice| {
        let base = k * stride;
        for local in 0..stride {
            let om = omega[base + local];
            slice[local] = libm::sqrt(om[0] * om[0] + om[1] * om[1] + om[2] * om[2]);
        }
    });

    // Confinement force f = eps * dx * (N x omega) at each cell center.
    let mut force = vec![[0.0_f64; 3]; cells];
    let solid = &grid.solid;
    let scale = eps * dx * dt;
    parallel_write_slices(&mut force, nz, stride, threads, |k, slice| {
        if k == 0 || k + 1 == nz {
            return;
        }
        for j in 1..(ny - 1) {
            for i in 1..(nx - 1) {
                let c = i + nx * (j + ny * k);
                if solid[c] != 0 {
                    continue;
                }
                let gx = (mag[c + 1] - mag[c - 1]) * inv_2dx;
                let gy = (mag[c + nx] - mag[c - nx]) * inv_2dx;
                let gz = (mag[c + stride] - mag[c - stride]) * inv_2dx;
                let g_len = libm::sqrt(gx * gx + gy * gy + gz * gz);
                if g_len < 1e-12 {
                    continue;
                }
                let nx_v = gx / g_len;
                let ny_v = gy / g_len;
                let nz_v = gz / g_len;
                let om = omega[c];
                slice[i + nx * j] = [
                    scale * (ny_v * om[2] - nz_v * om[1]),
                    scale * (nz_v * om[0] - nx_v * om[2]),
                    scale * (nx_v * om[1] - ny_v * om[0]),
                ];
            }
        }
    });

    // Distribute force onto interior staggered faces.
    let u_stride = (nx + 1) * ny;
    parallel_write_slices(&mut grid.u, nz, u_stride, threads, |k, slice| {
        for j in 0..ny {
            for i in 1..nx {
                let c_l = (i - 1) + nx * (j + ny * k);
                let c_r = i + nx * (j + ny * k);
                if solid[c_l] == 0 && solid[c_r] == 0 {
                    slice[i + (nx + 1) * j] += 0.5 * (force[c_l][0] + force[c_r][0]);
                }
            }
        }
    });
    let v_stride = nx * (ny + 1);
    parallel_write_slices(&mut grid.v, nz, v_stride, threads, |k, slice| {
        for j in 1..ny {
            for i in 0..nx {
                let c_b = i + nx * ((j - 1) + ny * k);
                let c_f = i + nx * (j + ny * k);
                if solid[c_b] == 0 && solid[c_f] == 0 {
                    slice[i + nx * j] += 0.5 * (force[c_b][1] + force[c_f][1]);
                }
            }
        }
    });
    let w_stride = nx * ny;
    parallel_write_slices(&mut grid.w, nz + 1, w_stride, threads, |k, slice| {
        if k == 0 || k == nz {
            return;
        }
        for j in 0..ny {
            for i in 0..nx {
                let c_b = i + nx * (j + ny * (k - 1));
                let c_t = i + nx * (j + ny * k);
                if solid[c_b] == 0 && solid[c_t] == 0 {
                    slice[i + nx * j] += 0.5 * (force[c_b][2] + force[c_t][2]);
                }
            }
        }
    });
}

fn sum_fluid_deterministic(
    values: &[f64],
    solid: &[u8],
    nx: usize,
    ny: usize,
    nz: usize,
    threads: usize,
) -> f64 {
    let stride = nx * ny;
    let slice_sums: Vec<f64> = parallel_slices(nz, threads, |k| {
        let base = k * stride;
        let mut s = 0.0_f64;
        for local in 0..stride {
            if solid[base + local] == 0 {
                s += values[base + local];
            }
        }
        s
    });
    let mut total = 0.0_f64;
    for s in slice_sums {
        total += s;
    }
    total
}

fn all_finite(values: &[f64], threads: usize) -> bool {
    let chunk = values.len().max(1).div_ceil(threads.clamp(1, 64));
    let slices = parallel_slices(values.len().div_ceil(chunk), threads, |idx| {
        let start = idx * chunk;
        let end = (start + chunk).min(values.len());
        values[start..end].iter().all(|v| v.is_finite())
    });
    slices.into_iter().all(|ok| ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Body, Collider};
    use formora_core::gas::{GasBoundaries, GasBoundaryKind, GasInflowShape};

    fn test_domain() -> GasDomain {
        GasDomain {
            bounds: [[-1.0, -1.0, 0.0], [1.0, 1.0, 2.0]],
            voxel_size: 0.25,
            boundaries: GasBoundaries::default(),
            inflows: vec![GasInflow {
                shape: GasInflowShape::Sphere { radius: 0.35 },
                position: [0.0, 0.0, 0.5],
                density: 1.0,
                temperature: 650.0,
                fuel: 0.8,
                velocity: [0.0, 0.0, 0.0],
            }],
            initial: Vec::new(),
            ambient_temperature: 293.15,
            dissipation: 0.0,
            temperature_cooling: 0.0,
            buoyancy_alpha: 0.25,
            buoyancy_beta: 0.035,
            vorticity: 0.5,
            combustion_rate: 1.5,
            ignition_temperature: 450.0,
            burn_temperature_gain: 900.0,
            burn_smoke_gain: 1.0,
            burn_flame_gain: 2.0,
            flame_decay: 2.0,
            pressure_tolerance: 5e-4,
            max_pressure_iterations: 500,
        }
    }

    #[test]
    fn combustion_produces_flame_and_heat() {
        let mut solver = GasSolver::new("fire", test_domain()).unwrap();
        let stats = solver.step_frame(1.0 / 60.0, &[], None, 1).unwrap();
        assert!(stats.max_divergence < 0.001);
        let max_flame = solver.grid.flame.iter().copied().fold(0.0_f64, f64::max);
        let max_temp = solver
            .grid
            .temperature
            .iter()
            .copied()
            .fold(0.0_f64, f64::max);
        assert!(max_flame > 0.0, "expected combustion flame > 0");
        assert!(max_temp > 650.0, "expected combustion heat > 650 K");
    }

    #[test]
    fn snapshot_restore_is_bit_identical() {
        let domain = test_domain();
        let mut a = GasSolver::new("s", domain.clone()).unwrap();
        for _ in 0..4 {
            a.step_frame(1.0 / 60.0, &[], None, 1).unwrap();
        }
        let cp = a.snapshot().unwrap();
        let mut b = GasSolver::restore("s", domain, &cp).unwrap();
        for _ in 0..4 {
            a.step_frame(1.0 / 60.0, &[], None, 1).unwrap();
            b.step_frame(1.0 / 60.0, &[], None, 1).unwrap();
        }
        assert_eq!(a.export_channel("density"), b.export_channel("density"));
        assert_eq!(
            a.export_channel("temperature"),
            b.export_channel("temperature")
        );
        assert_eq!(a.export_channel("flame"), b.export_channel("flame"));
    }

    #[test]
    fn unstable_solver_returns_fluid_unstable_naming_frame() {
        let mut d = test_domain();
        d.inflows[0].velocity = [1e8, 0.0, 0.0];
        let mut solver = GasSolver::new("boom", d).unwrap();
        let err = solver.step_frame(1.0 / 60.0, &[], None, 1).unwrap_err();
        assert_eq!(err.code, Code::FluidUnstable);
        assert!(err.message.contains("frame 1"), "err: {}", err.message);
    }

    #[test]
    fn kinematic_collider_enforces_zero_density() {
        let mut body = Body::new("paddle", BodyKind::Kinematic);
        body.position = [0.0, 0.0, 0.5];
        body.linear_velocity = [0.5, 0.0, 0.0];
        body.colliders = vec![Collider::new(Shape::Sphere { radius: 0.4 })];
        let desc = WorldDesc {
            bodies: vec![body],
            ..WorldDesc::default()
        };
        let (obs, complex) = extract_obstacles(&desc).unwrap();
        let mut solver = GasSolver::new("s", test_domain()).unwrap();
        for _ in 0..5 {
            solver
                .step_frame(1.0 / 60.0, &obs, complex.as_ref(), 1)
                .unwrap();
        }
        for k in 0..solver.grid.nz {
            for j in 0..solver.grid.ny {
                for i in 0..solver.grid.nx {
                    let c = solver.grid.cell_idx(i, j, k);
                    if solver.grid.solid[c] != 0 {
                        assert_eq!(solver.grid.density[c], 0.0);
                    }
                }
            }
        }
    }

    #[test]
    fn moving_closed_domain_conserves_density_within_10_percent() {
        let mut d = test_domain();
        d.inflows.clear();
        d.boundaries = GasBoundaries {
            min_x: GasBoundaryKind::Closed,
            max_x: GasBoundaryKind::Closed,
            min_y: GasBoundaryKind::Closed,
            max_y: GasBoundaryKind::Closed,
            min_z: GasBoundaryKind::Closed,
            max_z: GasBoundaryKind::Closed,
        };
        d.initial = vec![GasInflow {
            shape: GasInflowShape::Sphere { radius: 0.45 },
            position: [0.0, 0.0, 0.7],
            density: 1.0,
            temperature: 400.0,
            fuel: 0.0,
            velocity: [0.5, 0.0, 0.5],
        }];
        let mut solver = GasSolver::new("cons", d).unwrap();
        let s1 = solver.step_frame(1.0 / 60.0, &[], None, 1).unwrap();
        assert!(s1.max_divergence < 0.001);
        let d1: f64 = solver.grid.density.iter().sum();
        for _ in 2..=120 {
            let st = solver.step_frame(1.0 / 60.0, &[], None, 1).unwrap();
            assert!(st.max_divergence < 0.001, "div={}", st.max_divergence);
        }
        let d120: f64 = solver.grid.density.iter().sum();
        let rel = (d120 - d1).abs() / d1;
        assert!(
            rel < 0.10,
            "moving closed domain density drift {:.2}% ({d1} -> {d120})",
            rel * 100.0
        );
    }
}
