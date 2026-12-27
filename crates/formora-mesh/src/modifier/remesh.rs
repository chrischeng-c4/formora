//! Narrow-band voxel signed-distance remeshing using dual Surface Nets.
use crate::triangulate;
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::Mesh;
use formora_core::modifier::{MAX_EVALUATED_FACES, MAX_REMESH_GRID_POINTS, RemeshParams};
use formora_core::operation::Result;
use glam::DVec3;
use std::collections::BTreeMap;

fn limit_err(msg: String) -> Error {
    Error::new(Code::ModifierLimitExceeded, "/params/voxel_size", msg)
}

fn closest_point_on_triangle(p: DVec3, a: DVec3, b: DVec3, c: DVec3) -> DVec3 {
    let ab = b - a;
    let ac = c - a;
    let ap = p - a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }

    let bp = p - b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }

    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return a + ab * v;
    }

    let cp = p - c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }

    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return a + ac * w;
    }

    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return b + (c - b) * w;
    }

    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    a + ab * v + ac * w
}

/// Applies narrow-band voxel SDF remeshing via dual Surface Nets.
pub fn apply(input: &Mesh, params: &RemeshParams) -> Result<Mesh> {
    let tri_out = triangulate(input);
    if tri_out.triangles.is_empty() {
        return Ok(input.clone());
    }

    let tris: Vec<[DVec3; 3]> = tri_out
        .triangles
        .iter()
        .map(|t| t.map(|c| DVec3::from_array(input.position(input.corner_vertex(c)))))
        .collect();

    let mut min_p = tris[0][0];
    let mut max_p = tris[0][0];
    for t in &tris {
        for &p in t {
            min_p = min_p.min(p);
            max_p = max_p.max(p);
        }
    }

    let h = params.voxel_size;
    let pad = 2.0 * h + params.iso_level.abs();
    let origin = min_p - DVec3::splat(pad);
    let extent = (max_p + DVec3::splat(pad)) - origin;

    let nx = (libm::ceil(extent.x / h) as usize).saturating_add(2);
    let ny = (libm::ceil(extent.y / h) as usize).saturating_add(2);
    let nz = (libm::ceil(extent.z / h) as usize).saturating_add(2);

    let total_points = nx
        .checked_mul(ny)
        .and_then(|v| v.checked_mul(nz))
        .ok_or_else(|| limit_err("remesh grid dimensions overflow".into()))?;
    if total_points > MAX_REMESH_GRID_POINTS {
        return Err(limit_err(format!(
            "remesh grid would allocate {total_points} points, exceeding limit of {MAX_REMESH_GRID_POINTS}"
        )));
    }

    let idx = |ix: usize, iy: usize, iz: usize| (ix * ny + iy) * nz + iz;

    // 1. Determine exact inside/outside parity along every (ix, iy) Z-column.
    // Small deterministic XY offset avoids hitting exact triangle edges/vertices.
    let mut z_hits: Vec<Vec<f64>> = vec![Vec::new(); nx * ny];
    let eps_x = h * 1.137e-6;
    let eps_y = h * 1.791e-6;
    for t in &tris {
        let [a, b, c] = *t;
        let t_min_x = a.x.min(b.x).min(c.x);
        let t_max_x = a.x.max(b.x).max(c.x);
        let t_min_y = a.y.min(b.y).min(c.y);
        let t_max_y = a.y.max(b.y).max(c.y);

        let ix0 = libm::floor((t_min_x - origin.x) / h).max(0.0) as usize;
        let ix1 = (libm::ceil((t_max_x - origin.x) / h).max(0.0) as usize).min(nx - 1);
        let iy0 = libm::floor((t_min_y - origin.y) / h).max(0.0) as usize;
        let iy1 = (libm::ceil((t_max_y - origin.y) / h).max(0.0) as usize).min(ny - 1);

        let denom = (b.y - c.y) * (a.x - c.x) + (c.x - b.x) * (a.y - c.y);
        if denom.abs() < 1e-18 {
            continue;
        }
        let inv_denom = 1.0 / denom;

        for ix in ix0..=ix1 {
            let px = origin.x + ix as f64 * h + eps_x;
            for iy in iy0..=iy1 {
                let py = origin.y + iy as f64 * h + eps_y;
                let u = ((b.y - c.y) * (px - c.x) + (c.x - b.x) * (py - c.y)) * inv_denom;
                if !(0.0..=1.0).contains(&u) {
                    continue;
                }
                let v = ((c.y - a.y) * (px - c.x) + (a.x - c.x) * (py - c.y)) * inv_denom;
                if v < 0.0 || u + v > 1.0 {
                    continue;
                }
                let w = 1.0 - u - v;
                let pz = u * a.z + v * b.z + w * c.z;
                z_hits[ix * ny + iy].push(pz);
            }
        }
    }

    let mut inside = vec![false; total_points];
    for ix in 0..nx {
        for iy in 0..ny {
            let hits = &mut z_hits[ix * ny + iy];
            if hits.is_empty() {
                continue;
            }
            hits.sort_by(|a, b| a.total_cmp(b));
            let mut hit_idx = 0usize;
            let mut parity = false;
            for iz in 0..nz {
                let pz = origin.z + iz as f64 * h;
                while hit_idx < hits.len() && hits[hit_idx] <= pz {
                    parity = !parity;
                    hit_idx += 1;
                }
                inside[idx(ix, iy, iz)] = parity;
            }
        }
    }

    // 2. Narrow-band unsigned distance around all triangles.
    let band = 2.5 * h + params.iso_level.abs();
    let mut dist_sq = vec![f64::INFINITY; total_points];
    for t in &tris {
        let [a, b, c] = *t;
        let t_min = a.min(b).min(c) - DVec3::splat(band);
        let t_max = a.max(b).max(c) + DVec3::splat(band);

        let ix0 = libm::floor((t_min.x - origin.x) / h).max(0.0) as usize;
        let ix1 = (libm::ceil((t_max.x - origin.x) / h).max(0.0) as usize).min(nx - 1);
        let iy0 = libm::floor((t_min.y - origin.y) / h).max(0.0) as usize;
        let iy1 = (libm::ceil((t_max.y - origin.y) / h).max(0.0) as usize).min(ny - 1);
        let iz0 = libm::floor((t_min.z - origin.z) / h).max(0.0) as usize;
        let iz1 = (libm::ceil((t_max.z - origin.z) / h).max(0.0) as usize).min(nz - 1);

        for ix in ix0..=ix1 {
            let px = origin.x + ix as f64 * h;
            for iy in iy0..=iy1 {
                let py = origin.y + iy as f64 * h;
                for iz in iz0..=iz1 {
                    let pz = origin.z + iz as f64 * h;
                    let p = DVec3::new(px, py, pz);
                    let cp = closest_point_on_triangle(p, a, b, c);
                    let d2 = (p - cp).length_squared();
                    let gi = idx(ix, iy, iz);
                    if d2 < dist_sq[gi] {
                        dist_sq[gi] = d2;
                    }
                }
            }
        }
    }

    let sdf = |ix: usize, iy: usize, iz: usize| -> f64 {
        let gi = idx(ix, iy, iz);
        let d = if dist_sq[gi].is_finite() {
            dist_sq[gi].sqrt()
        } else {
            band
        };
        let signed = if inside[gi] { -d } else { d };
        signed - params.iso_level
    };

    // 3. Surface Nets: for each active cell (containing a sign change), place one vertex
    // at the average of its 12 edge zero-crossings.
    const CORNERS: [[usize; 3]; 8] = [
        [0, 0, 0],
        [1, 0, 0],
        [0, 1, 0],
        [1, 1, 0],
        [0, 0, 1],
        [1, 0, 1],
        [0, 1, 1],
        [1, 1, 1],
    ];
    const EDGES: [[usize; 2]; 12] = [
        [0, 1],
        [2, 3],
        [4, 5],
        [6, 7],
        [0, 2],
        [1, 3],
        [4, 6],
        [5, 7],
        [0, 4],
        [1, 5],
        [2, 6],
        [3, 7],
    ];

    let mut cell_to_vert: BTreeMap<(usize, usize, usize), u32> = BTreeMap::new();
    let mut positions: Vec<[f64; 3]> = Vec::new();

    for ix in 0..(nx - 1) {
        for iy in 0..(ny - 1) {
            for iz in 0..(nz - 1) {
                let mut vals = [0.0; 8];
                let mut neg_count = 0usize;
                for (ci, c) in CORNERS.iter().enumerate() {
                    let v = sdf(ix + c[0], iy + c[1], iz + c[2]);
                    vals[ci] = v;
                    if v < 0.0 {
                        neg_count += 1;
                    }
                }
                if neg_count == 0 || neg_count == 8 {
                    continue;
                }
                let mut sum = DVec3::ZERO;
                let mut count = 0usize;
                for &[a, b] in &EDGES {
                    let va = vals[a];
                    let vb = vals[b];
                    if (va < 0.0) != (vb < 0.0) {
                        let t = (va / (va - vb)).clamp(0.0, 1.0);
                        let ca = CORNERS[a];
                        let cb = CORNERS[b];
                        let pa = DVec3::new(
                            (ix + ca[0]) as f64,
                            (iy + ca[1]) as f64,
                            (iz + ca[2]) as f64,
                        );
                        let pb = DVec3::new(
                            (ix + cb[0]) as f64,
                            (iy + cb[1]) as f64,
                            (iz + cb[2]) as f64,
                        );
                        sum += origin + (pa + (pb - pa) * t) * h;
                        count += 1;
                    }
                }
                if count > 0 {
                    let vi = positions.len() as u32;
                    positions.push((sum / count as f64).to_array());
                    cell_to_vert.insert((ix, iy, iz), vi);
                }
            }
        }
    }

    // 4. Emit one quad per interior sign-changing grid edge connecting its 4 surrounding cells.
    let mut faces: Vec<[u32; 4]> = Vec::new();
    let mut try_emit = |c0: (usize, usize, usize),
                        c1: (usize, usize, usize),
                        c2: (usize, usize, usize),
                        c3: (usize, usize, usize),
                        flip: bool|
     -> Result<()> {
        if let (Some(&v0), Some(&v1), Some(&v2), Some(&v3)) = (
            cell_to_vert.get(&c0),
            cell_to_vert.get(&c1),
            cell_to_vert.get(&c2),
            cell_to_vert.get(&c3),
        ) {
            if faces.len() >= MAX_EVALUATED_FACES {
                return Err(limit_err(format!(
                    "remesh would exceed {MAX_EVALUATED_FACES} faces"
                )));
            }
            if flip {
                faces.push([v0, v3, v2, v1]);
            } else {
                faces.push([v0, v1, v2, v3]);
            }
        }
        Ok(())
    };

    // X-parallel edges (ix, iy, iz) -> (ix+1, iy, iz), surrounded by y in {iy-1, iy}, z in {iz-1, iz}.
    for ix in 0..(nx - 1) {
        for iy in 1..(ny - 1) {
            for iz in 1..(nz - 1) {
                let s0 = sdf(ix, iy, iz) < 0.0;
                let s1 = sdf(ix + 1, iy, iz) < 0.0;
                if s0 != s1 {
                    // Normal points +X when s0 is inside (true) and s1 is outside (false).
                    try_emit(
                        (ix, iy - 1, iz - 1),
                        (ix, iy, iz - 1),
                        (ix, iy, iz),
                        (ix, iy - 1, iz),
                        !s0,
                    )?;
                }
            }
        }
    }

    // Y-parallel edges (ix, iy, iz) -> (ix, iy+1, iz), surrounded by z in {iz-1, iz}, x in {ix-1, ix}.
    for ix in 1..(nx - 1) {
        for iy in 0..(ny - 1) {
            for iz in 1..(nz - 1) {
                let s0 = sdf(ix, iy, iz) < 0.0;
                let s1 = sdf(ix, iy + 1, iz) < 0.0;
                if s0 != s1 {
                    try_emit(
                        (ix - 1, iy, iz - 1),
                        (ix - 1, iy, iz),
                        (ix, iy, iz),
                        (ix, iy, iz - 1),
                        !s0,
                    )?;
                }
            }
        }
    }

    // Z-parallel edges (ix, iy, iz) -> (ix, iy, iz+1), surrounded by x in {ix-1, ix}, y in {iy-1, iy}.
    for ix in 1..(nx - 1) {
        for iy in 1..(ny - 1) {
            for iz in 0..(nz - 1) {
                let s0 = sdf(ix, iy, iz) < 0.0;
                let s1 = sdf(ix, iy, iz + 1) < 0.0;
                if s0 != s1 {
                    try_emit(
                        (ix - 1, iy - 1, iz),
                        (ix, iy - 1, iz),
                        (ix, iy, iz),
                        (ix - 1, iy, iz),
                        !s0,
                    )?;
                }
            }
        }
    }

    Mesh::from_faces(&positions, &faces)
        .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))
}
