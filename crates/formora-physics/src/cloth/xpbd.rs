//! Clean-room deterministic XPBD cloth solver (stretch, shear, dihedral bending, pins, pressure,
//! wind/force-field coupling) with sorted graph coloring for thread-count-independent output.
use super::collision::{
    ColliderObstacle, SelfCollisionOptions, resolve_external_colliders, resolve_self_collision,
};
use crate::{Field, FieldKind};
use formora_core::cloth::ClothConfig;
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use glam::DVec3;
use std::collections::{BTreeMap, BTreeSet};

const AIR_DENSITY: f64 = 1.225;
const CONSTRAINT_ITERS: usize = 2;

#[derive(Clone, Copy)]
pub struct DistanceConstraint {
    pub a: usize,
    pub b: usize,
    pub rest_length: f64,
    pub compliance: f64,
}

#[derive(Clone, Copy)]
pub struct BendingConstraint {
    pub p1: usize,
    pub p2: usize,
    pub p3: usize,
    pub p4: usize,
    pub rest_angle: f64,
    pub compliance: f64,
}

/// Deterministic graph coloring grouping non-overlapping constraint indices.
pub(crate) fn color_constraints<const K: usize>(
    vertex_count: usize,
    constraints: impl Iterator<Item = [usize; K]>,
) -> Vec<Vec<usize>> {
    // Low 64 colors stored in a bitmask per vertex; overflow colors stored in a sorted vec.
    let mut mask_used: Vec<u64> = vec![0; vertex_count];
    let mut extra_used: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut colors: Vec<Vec<usize>> = Vec::new();

    for (ci, verts) in constraints.enumerate() {
        let mut combined_mask = 0_u64;
        for &v in &verts {
            combined_mask |= mask_used[v];
        }
        let chosen = if combined_mask != u64::MAX {
            (!combined_mask).trailing_zeros() as usize
        } else {
            let mut c = 64usize;
            loop {
                let conflict = verts
                    .iter()
                    .any(|&v| extra_used.get(&v).is_some_and(|list| list.contains(&c)));
                if !conflict {
                    break c;
                }
                c += 1;
            }
        };
        if chosen < 64 {
            let bit = 1_u64 << chosen;
            for &v in &verts {
                mask_used[v] |= bit;
            }
        } else {
            for &v in &verts {
                extra_used.entry(v).or_default().push(chosen);
            }
        }
        if chosen >= colors.len() {
            colors.resize_with(chosen + 1, Vec::new);
        }
        colors[chosen].push(ci);
    }
    colors
}

/// Signed volume of a triangle mesh (absolute value is the enclosed volume for closed meshes).
pub fn signed_volume(positions: &[DVec3], triangles: &[[usize; 3]]) -> f64 {
    let mut sum = 0.0;
    for &[a, b, c] in triangles {
        sum += positions[a].dot(positions[b].cross(positions[c]));
    }
    sum / 6.0
}

fn dihedral_angle(p1: DVec3, p2: DVec3, p3: DVec3, p4: DVec3) -> Option<f64> {
    let q2 = p2 - p1;
    let q3 = p3 - p1;
    let q4 = p4 - p1;
    let c1 = q2.cross(q3);
    let c2 = q4.cross(q2);
    let l1 = c1.length();
    let l2 = c2.length();
    if l1 <= 1e-12 || l2 <= 1e-12 {
        return None;
    }
    let n1 = c1 / l1;
    let n2 = c2 / l2;
    let d = n1.dot(n2).clamp(-1.0, 1.0);
    Some(libm::acos(d))
}

fn solve_distance_one(
    c: DistanceConstraint,
    lambda_prev: f64,
    positions: &[DVec3],
    inv_masses: &[f64],
    alpha_scale: f64,
) -> (DVec3, DVec3, f64) {
    let wa = inv_masses[c.a];
    let wb = inv_masses[c.b];
    let w_sum = wa + wb;
    if w_sum <= 0.0 {
        return (DVec3::ZERO, DVec3::ZERO, lambda_prev);
    }
    let delta = positions[c.b] - positions[c.a];
    let len = delta.length();
    if len <= 1e-12 {
        return (DVec3::ZERO, DVec3::ZERO, lambda_prev);
    }
    let constraint = len - c.rest_length;
    let alpha_tilde = c.compliance * alpha_scale;
    let denom = w_sum + alpha_tilde;
    let dlambda = (-constraint - alpha_tilde * lambda_prev) / denom;
    let grad = delta / len;
    let da = -grad * (wa * dlambda);
    let db = grad * (wb * dlambda);
    (da, db, lambda_prev + dlambda)
}

fn solve_bending_one(
    c: BendingConstraint,
    lambda_prev: f64,
    positions: &[DVec3],
    inv_masses: &[f64],
    alpha_scale: f64,
) -> ([DVec3; 4], f64) {
    let w1 = inv_masses[c.p1];
    let w2 = inv_masses[c.p2];
    let w3 = inv_masses[c.p3];
    let w4 = inv_masses[c.p4];
    if w1 + w2 + w3 + w4 <= 0.0 {
        return ([DVec3::ZERO; 4], lambda_prev);
    }
    let p1 = positions[c.p1];
    let q2 = positions[c.p2] - p1;
    let q3 = positions[c.p3] - p1;
    let q4 = positions[c.p4] - p1;
    let c1 = q2.cross(q3);
    let c2 = q4.cross(q2);
    let l1 = c1.length();
    let l2 = c2.length();
    if l1 <= 1e-12 || l2 <= 1e-12 {
        return ([DVec3::ZERO; 4], lambda_prev);
    }
    let n1 = c1 / l1;
    let n2 = c2 / l2;
    let d = n1.dot(n2).clamp(-1.0, 1.0);
    let sin_sq = 1.0 - d * d;
    if sin_sq <= 1e-12 {
        return ([DVec3::ZERO; 4], lambda_prev);
    }
    let inv_l1 = 1.0 / l1;
    let inv_l2 = 1.0 / l2;
    let u1 = n2 - n1 * d;
    let u2 = n1 - n2 * d;
    let g3 = u1.cross(q2) * inv_l1;
    let g4 = q2.cross(u2) * inv_l2;
    let g2 = (q3.cross(u1) * inv_l1) + (u2.cross(q4) * inv_l2);
    let g1 = -(g2 + g3 + g4);

    let w_sum = w1 * g1.length_squared()
        + w2 * g2.length_squared()
        + w3 * g3.length_squared()
        + w4 * g4.length_squared();
    if w_sum <= 1e-12 {
        return ([DVec3::ZERO; 4], lambda_prev);
    }
    let sin_theta = libm::sqrt(sin_sq);
    let constraint = libm::acos(d) - c.rest_angle;
    let alpha_tilde = c.compliance * alpha_scale;
    // C = acos(d) - rest_angle => grad C = -(1 / sin_theta) * grad d.
    // Multiply by -sin_theta to cancel the 1 / sin_theta factor stably.
    let s = -sin_theta * (-constraint - alpha_tilde * lambda_prev) / (w_sum + alpha_tilde * sin_sq);
    let dlambda =
        (-constraint - alpha_tilde * lambda_prev) * sin_sq / (w_sum + alpha_tilde * sin_sq);
    (
        [g1 * (w1 * s), g2 * (w2 * s), g3 * (w3 * s), g4 * (w4 * s)],
        lambda_prev + dlambda,
    )
}

/// Deterministic smooth pseudo-noise for turbulence force fields using `libm`.
pub(crate) fn turbulence_sample(pos: DVec3, t: f64, size: f64, period: f64, seed: u64) -> DVec3 {
    let s = size.max(1e-6);
    let p = period.max(1e-6);
    let phase = ((seed % 10_000) as f64) * 0.618_033_988_749_895;
    let q = pos / s;
    let wt = t / p * std::f64::consts::TAU;
    let x = libm::sin(q.y * 1.7 + q.z * 1.3 + wt + phase)
        * libm::cos(q.x * 1.1 - wt * 0.7 + phase * 0.5);
    let y = libm::sin(q.z * 1.9 + q.x * 1.5 + wt * 1.1 + phase * 1.3)
        * libm::cos(q.y * 1.2 + wt * 0.5 - phase);
    let z = libm::sin(q.x * 1.4 + q.y * 1.6 - wt * 0.9 + phase * 2.1)
        * libm::cos(q.z * 1.3 + wt * 0.8 + phase * 0.7);
    DVec3::new(x, y, z)
}

/// Stateful deterministic XPBD cloth solver instance.
pub struct ClothSolver {
    pub config: ClothConfig,
    pub rest_positions: Vec<DVec3>,
    pub positions: Vec<DVec3>,
    pub velocities: Vec<DVec3>,
    pub pinned_positions: Vec<Option<DVec3>>,
    pub inv_masses: Vec<f64>,
    pub masses: Vec<f64>,
    pub total_mass: f64,
    pub triangles: Vec<[usize; 3]>,
    pub stretch: Vec<DistanceConstraint>,
    pub stretch_colors: Vec<Vec<usize>>,
    pub shear: Vec<DistanceConstraint>,
    pub shear_colors: Vec<Vec<usize>>,
    pub bending: Vec<BendingConstraint>,
    pub bending_colors: Vec<Vec<usize>>,
    pub initial_signed_volume: f64,
    pub sim_time: f64,
    contact_normals: Vec<Option<DVec3>>,
}

impl ClothSolver {
    /// Builds a deterministic XPBD cloth solver from rest-pose world positions and triangles.
    pub fn new(
        config: ClothConfig,
        rest_positions: Vec<DVec3>,
        triangles: Vec<[usize; 3]>,
        pinned_mask: &[bool],
    ) -> Self {
        let n = rest_positions.len();
        let mut masses = vec![0.0; n];
        for &[a, b, c] in &triangles {
            let area = 0.5
                * (rest_positions[b] - rest_positions[a])
                    .cross(rest_positions[c] - rest_positions[a])
                    .length();
            let tri_mass = area * config.area_density;
            let third = tri_mass / 3.0;
            masses[a] += third;
            masses[b] += third;
            masses[c] += third;
        }
        let min_mass = 1e-8;
        let mut inv_masses = vec![0.0; n];
        let mut pinned_positions = vec![None; n];
        let mut total_mass = 0.0;
        for i in 0..n {
            if masses[i] < min_mass {
                masses[i] = min_mass;
            }
            total_mass += masses[i];
            if pinned_mask.get(i).copied().unwrap_or(false) {
                inv_masses[i] = 0.0;
                pinned_positions[i] = Some(rest_positions[i]);
            } else {
                inv_masses[i] = 1.0 / masses[i];
            }
        }

        // Collect unique sorted edges and their incident opposite vertices.
        type EdgeOpposites = BTreeMap<(usize, usize), Vec<(usize, usize, usize)>>;
        let mut edge_opps: EdgeOpposites = BTreeMap::new();
        for &[a, b, c] in &triangles {
            for (u, v, opp) in [(a, b, c), (b, c, a), (c, a, b)] {
                let key = if u < v { (u, v) } else { (v, u) };
                edge_opps.entry(key).or_default().push((u, v, opp));
            }
        }

        let mut stretch = Vec::with_capacity(edge_opps.len());
        let mut shear_set: BTreeSet<(usize, usize)> = BTreeSet::new();
        let mut bending = Vec::new();
        for (&(a, b), opps) in &edge_opps {
            let rest_length = (rest_positions[b] - rest_positions[a]).length();
            if rest_length > 1e-12 {
                stretch.push(DistanceConstraint {
                    a,
                    b,
                    rest_length,
                    compliance: config.stretch_compliance,
                });
            }
            if opps.len() == 2 {
                let (u0, v0, c0) = opps[0];
                let (_, _, c1) = opps[1];
                if c0 != c1 && c0 != a && c0 != b && c1 != a && c1 != b {
                    let s_key = if c0 < c1 { (c0, c1) } else { (c1, c0) };
                    shear_set.insert(s_key);
                    // Preserve orientation from the first incident triangle `(u0, v0, c0)`.
                    if let Some(rest_angle) = dihedral_angle(
                        rest_positions[u0],
                        rest_positions[v0],
                        rest_positions[c0],
                        rest_positions[c1],
                    ) {
                        bending.push(BendingConstraint {
                            p1: u0,
                            p2: v0,
                            p3: c0,
                            p4: c1,
                            rest_angle,
                            compliance: config.bending_compliance,
                        });
                    }
                }
            }
        }

        let mut shear = Vec::with_capacity(shear_set.len());
        for (a, b) in shear_set {
            let rest_length = (rest_positions[b] - rest_positions[a]).length();
            if rest_length > 1e-12 {
                shear.push(DistanceConstraint {
                    a,
                    b,
                    rest_length,
                    compliance: config.shear_compliance,
                });
            }
        }

        bending.sort_by_key(|c| (c.p1, c.p2, c.p3, c.p4));

        let stretch_colors = color_constraints(n, stretch.iter().map(|c| [c.a, c.b]));
        let shear_colors = color_constraints(n, shear.iter().map(|c| [c.a, c.b]));
        let bending_colors = color_constraints(n, bending.iter().map(|c| [c.p1, c.p2, c.p3, c.p4]));

        let initial_signed_volume = signed_volume(&rest_positions, &triangles);
        let positions = rest_positions.clone();
        let velocities = vec![DVec3::ZERO; n];
        let contact_normals = vec![None; n];

        Self {
            config,
            rest_positions,
            positions,
            velocities,
            pinned_positions,
            inv_masses,
            masses,
            total_mass: total_mass.max(1e-8),
            triangles,
            stretch,
            stretch_colors,
            shear,
            shear_colors,
            bending,
            bending_colors,
            initial_signed_volume,
            sim_time: 0.0,
            contact_normals,
        }
    }

    /// Advances the cloth by one frame (`step_seconds`) in `config.substeps` equal XPBD substeps.
    /// Produces bit-identical results for any `threads >= 1`.
    pub fn step_frame(
        &mut self,
        step_seconds: f64,
        gravity: DVec3,
        obstacles: &[ColliderObstacle],
        fields: &[Field],
        seed: u64,
        threads: usize,
    ) -> Result<()> {
        let substeps = self.config.substeps.max(1);
        let dt = step_seconds / (substeps as f64);
        let alpha_scale = 1.0 / (dt * dt);
        let frame_damp = (1.0 - self.config.damping).clamp(0.0, 1.0);
        let substep_damp = libm::pow(frame_damp, 1.0 / (substeps as f64));
        let n = self.positions.len();
        let mut prev_positions = vec![DVec3::ZERO; n];
        let mut forces = vec![DVec3::ZERO; n];
        let mut stretch_lambdas = vec![0.0; self.stretch.len()];
        let mut shear_lambdas = vec![0.0; self.shear.len()];
        let mut bending_lambdas = vec![0.0; self.bending.len()];
        let mut sorted_fields: Vec<&Field> = fields.iter().collect();
        sorted_fields.sort_by(|a, b| a.id.cmp(&b.id));
        let use_threads = threads.max(1);
        let margin = self.config.thickness;

        for _ in 0..substeps {
            // 1. Accumulate deterministic gravity + force-field forces.
            for f in &mut forces {
                *f = DVec3::ZERO;
            }
            let mut total_drag = 0.0;
            for field in &sorted_fields {
                match field.kind {
                    FieldKind::Uniform { force } => {
                        let v_wind = DVec3::from_array(force);
                        for &[a, b, c] in &self.triangles {
                            let pa = self.positions[a];
                            let pb = self.positions[b];
                            let pc = self.positions[c];
                            let cross = (pb - pa).cross(pc - pa);
                            let double_area = cross.length();
                            if double_area <= 1e-12 {
                                continue;
                            }
                            let area = 0.5 * double_area;
                            let normal = cross / double_area;
                            let v_tri =
                                (self.velocities[a] + self.velocities[b] + self.velocities[c])
                                    / 3.0;
                            let v_rel = v_wind - v_tri;
                            let speed = v_rel.length();
                            let f_normal =
                                normal * (0.5 * AIR_DENSITY * speed * v_rel.dot(normal) * area);
                            let f_shear = v_rel * (0.1 * AIR_DENSITY * speed * area);
                            let f_tri = f_normal + f_shear;
                            // Bound explicit aerodynamic impulse so high speed never overshoots.
                            let tri_mass =
                                (self.masses[a] + self.masses[b] + self.masses[c]).max(1e-8);
                            let max_f = tri_mass * speed / dt;
                            let f_len = f_tri.length();
                            let f_clamped = if f_len > max_f && f_len > 1e-12 {
                                f_tri * (max_f / f_len)
                            } else {
                                f_tri
                            };
                            let f_each = f_clamped / 3.0;
                            forces[a] += f_each;
                            forces[b] += f_each;
                            forces[c] += f_each;
                        }
                    }
                    FieldKind::Point {
                        position,
                        strength,
                        radius,
                    } => {
                        let origin = DVec3::from_array(position);
                        for (i, force) in forces.iter_mut().enumerate() {
                            if self.inv_masses[i] == 0.0 {
                                continue;
                            }
                            let d = self.positions[i] - origin;
                            let dist = d.length();
                            if dist <= 1e-12 || radius.is_some_and(|r| dist > r) {
                                continue;
                            }
                            let scale = self.masses[i] / self.total_mass;
                            *force += (d / dist) * (strength * scale);
                        }
                    }
                    FieldKind::Vortex {
                        position,
                        axis,
                        strength,
                        radius,
                    } => {
                        let origin = DVec3::from_array(position);
                        let axis_dir = DVec3::from_array(axis).normalize_or_zero();
                        if axis_dir.length_squared() > 0.5 {
                            for (i, force) in forces.iter_mut().enumerate() {
                                if self.inv_masses[i] == 0.0 {
                                    continue;
                                }
                                let d = self.positions[i] - origin;
                                if radius.is_some_and(|r| d.length() > r) {
                                    continue;
                                }
                                let tan = axis_dir.cross(d);
                                let tlen = tan.length();
                                if tlen > 1e-12 {
                                    let scale = self.masses[i] / self.total_mass;
                                    *force += (tan / tlen) * (strength * scale);
                                }
                            }
                        }
                    }
                    FieldKind::Turbulence {
                        strength,
                        size,
                        period,
                    } => {
                        for (i, force) in forces.iter_mut().enumerate() {
                            if self.inv_masses[i] == 0.0 {
                                continue;
                            }
                            let sample = turbulence_sample(
                                self.positions[i],
                                self.sim_time,
                                size,
                                period,
                                seed,
                            );
                            let scale = self.masses[i] / self.total_mass;
                            *force += sample * (strength * scale);
                        }
                    }
                    FieldKind::Drag { coefficient } => {
                        total_drag += coefficient.max(0.0);
                    }
                }
            }

            // 2. Predict positions (semi-implicit Euler).
            for i in 0..n {
                prev_positions[i] = self.positions[i];
                if let Some(pin) = self.pinned_positions[i] {
                    self.positions[i] = pin;
                    self.velocities[i] = DVec3::ZERO;
                } else {
                    let mut vel =
                        self.velocities[i] + (gravity + forces[i] * self.inv_masses[i]) * dt;
                    if total_drag > 0.0 {
                        let k =
                            total_drag * (self.masses[i] / self.total_mass) * self.inv_masses[i];
                        vel /= 1.0 + k * dt;
                    }
                    self.velocities[i] = vel;
                    self.positions[i] += vel * dt;
                }
            }

            // 3. Reset Lagrange multipliers and solve graph-colored XPBD constraints.
            stretch_lambdas.fill(0.0);
            shear_lambdas.fill(0.0);
            bending_lambdas.fill(0.0);
            let mut pressure_lambda = 0.0;

            for _ in 0..CONSTRAINT_ITERS {
                solve_distance_colors(
                    &self.stretch,
                    &self.stretch_colors,
                    &mut stretch_lambdas,
                    &mut self.positions,
                    &self.inv_masses,
                    alpha_scale,
                    use_threads,
                );
                solve_distance_colors(
                    &self.shear,
                    &self.shear_colors,
                    &mut shear_lambdas,
                    &mut self.positions,
                    &self.inv_masses,
                    alpha_scale,
                    use_threads,
                );
                solve_bending_colors(
                    &self.bending,
                    &self.bending_colors,
                    &mut bending_lambdas,
                    &mut self.positions,
                    &self.inv_masses,
                    alpha_scale,
                    use_threads,
                );
                if let Some(target_mult) = self.config.pressure {
                    if target_mult > 0.0 && self.initial_signed_volume.abs() > 1e-12 {
                        let p_compliance = self.config.pressure_compliance.unwrap_or(0.0);
                        pressure_lambda = solve_volume_pressure(
                            &mut self.positions,
                            &self.inv_masses,
                            &self.triangles,
                            self.initial_signed_volume,
                            target_mult,
                            p_compliance * alpha_scale,
                            pressure_lambda,
                        );
                    }
                }
            }

            // 4. External collider projection and optional self-collision.
            resolve_external_colliders(
                &mut self.positions,
                &prev_positions,
                &self.inv_masses,
                obstacles,
                margin,
                &mut self.contact_normals,
            );
            if self.config.self_collision {
                resolve_self_collision(
                    &mut self.positions,
                    &self.rest_positions,
                    &self.inv_masses,
                    &self.triangles,
                    &self.contact_normals,
                    SelfCollisionOptions {
                        target_sep: margin,
                        passes: 3,
                        threads: use_threads,
                    },
                );
                resolve_external_colliders(
                    &mut self.positions,
                    &prev_positions,
                    &self.inv_masses,
                    obstacles,
                    margin,
                    &mut self.contact_normals,
                );
            }

            // 5. Enforce exact pin lock, update velocities, and apply linear damping.
            for (i, &prev_p) in prev_positions.iter().enumerate() {
                if let Some(pin) = self.pinned_positions[i] {
                    self.positions[i] = pin;
                    self.velocities[i] = DVec3::ZERO;
                } else {
                    let p = self.positions[i];
                    if !p.is_finite() {
                        return Err(Error::new(
                            Code::ClothInvalidValue,
                            "",
                            format!("cloth solver diverged to non-finite position at vertex {i}"),
                        ));
                    }
                    self.velocities[i] = ((p - prev_p) / dt) * substep_damp;
                }
            }

            self.sim_time += dt;
        }
        Ok(())
    }

    /// Exports current vertex positions as `[f64; 3]` array slice.
    pub fn positions_array(&self) -> Vec<[f64; 3]> {
        self.positions.iter().map(|p| p.to_array()).collect()
    }
}

pub(crate) fn solve_distance_colors(
    constraints: &[DistanceConstraint],
    colors: &[Vec<usize>],
    lambdas: &mut [f64],
    positions: &mut [DVec3],
    inv_masses: &[f64],
    alpha_scale: f64,
    threads: usize,
) {
    for color in colors {
        if color.is_empty() {
            continue;
        }
        if threads > 1 && color.len() >= 32 {
            let chunk_count = threads.min(color.len());
            let chunk_size = color.len().div_ceil(chunk_count);
            let pos_ref: &[DVec3] = positions;
            let lam_ref: &[f64] = lambdas;
            let results: Vec<Vec<(usize, DVec3, DVec3, f64)>> = std::thread::scope(|scope| {
                let handles: Vec<_> = color
                    .chunks(chunk_size)
                    .map(|chunk| {
                        scope.spawn(move || {
                            let mut out = Vec::with_capacity(chunk.len());
                            for &ci in chunk {
                                let (da, db, new_lam) = solve_distance_one(
                                    constraints[ci],
                                    lam_ref[ci],
                                    pos_ref,
                                    inv_masses,
                                    alpha_scale,
                                );
                                out.push((ci, da, db, new_lam));
                            }
                            out
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or_default())
                    .collect()
            });
            for chunk in results {
                for (ci, da, db, new_lam) in chunk {
                    let c = constraints[ci];
                    positions[c.a] += da;
                    positions[c.b] += db;
                    lambdas[ci] = new_lam;
                }
            }
        } else {
            for &ci in color {
                let c = constraints[ci];
                let (da, db, new_lam) =
                    solve_distance_one(c, lambdas[ci], positions, inv_masses, alpha_scale);
                positions[c.a] += da;
                positions[c.b] += db;
                lambdas[ci] = new_lam;
            }
        }
    }
}

fn solve_bending_colors(
    constraints: &[BendingConstraint],
    colors: &[Vec<usize>],
    lambdas: &mut [f64],
    positions: &mut [DVec3],
    inv_masses: &[f64],
    alpha_scale: f64,
    threads: usize,
) {
    for color in colors {
        if color.is_empty() {
            continue;
        }
        if threads > 1 && color.len() >= 32 {
            let chunk_count = threads.min(color.len());
            let chunk_size = color.len().div_ceil(chunk_count);
            let pos_ref: &[DVec3] = positions;
            let lam_ref: &[f64] = lambdas;
            let results: Vec<Vec<(usize, [DVec3; 4], f64)>> = std::thread::scope(|scope| {
                let handles: Vec<_> = color
                    .chunks(chunk_size)
                    .map(|chunk| {
                        scope.spawn(move || {
                            let mut out = Vec::with_capacity(chunk.len());
                            for &ci in chunk {
                                let (deltas, new_lam) = solve_bending_one(
                                    constraints[ci],
                                    lam_ref[ci],
                                    pos_ref,
                                    inv_masses,
                                    alpha_scale,
                                );
                                out.push((ci, deltas, new_lam));
                            }
                            out
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or_default())
                    .collect()
            });
            for chunk in results {
                for (ci, deltas, new_lam) in chunk {
                    let c = constraints[ci];
                    positions[c.p1] += deltas[0];
                    positions[c.p2] += deltas[1];
                    positions[c.p3] += deltas[2];
                    positions[c.p4] += deltas[3];
                    lambdas[ci] = new_lam;
                }
            }
        } else {
            for &ci in color {
                let c = constraints[ci];
                let (deltas, new_lam) =
                    solve_bending_one(c, lambdas[ci], positions, inv_masses, alpha_scale);
                positions[c.p1] += deltas[0];
                positions[c.p2] += deltas[1];
                positions[c.p3] += deltas[2];
                positions[c.p4] += deltas[3];
                lambdas[ci] = new_lam;
            }
        }
    }
}

fn solve_volume_pressure(
    positions: &mut [DVec3],
    inv_masses: &[f64],
    triangles: &[[usize; 3]],
    initial_signed_volume: f64,
    target_multiplier: f64,
    alpha_tilde: f64,
    lambda_prev: f64,
) -> f64 {
    let sign = if initial_signed_volume >= 0.0 {
        1.0
    } else {
        -1.0
    };
    let target_vol = initial_signed_volume.abs() * target_multiplier;
    let current_vol = sign * signed_volume(positions, triangles);
    let constraint = current_vol - target_vol;
    let mut grads = vec![DVec3::ZERO; positions.len()];
    let scale = sign / 6.0;
    for &[a, b, c] in triangles {
        let pa = positions[a];
        let pb = positions[b];
        let pc = positions[c];
        grads[a] += pb.cross(pc) * scale;
        grads[b] += pc.cross(pa) * scale;
        grads[c] += pa.cross(pb) * scale;
    }
    let mut w_sum = 0.0;
    for i in 0..positions.len() {
        w_sum += inv_masses[i] * grads[i].length_squared();
    }
    let denom = w_sum + alpha_tilde;
    if denom <= 1e-18 {
        return lambda_prev;
    }
    let dlambda = (-constraint - alpha_tilde * lambda_prev) / denom;
    for i in 0..positions.len() {
        if inv_masses[i] > 0.0 {
            positions[i] += grads[i] * (inv_masses[i] * dlambda);
        }
    }
    lambda_prev + dlambda
}
