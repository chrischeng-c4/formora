//! Centripetal Catmull-Rom road splines, quad ribbon meshes, non-destructive additive
//! terrain leveling, and PCG exclusion corridor generation.
//! See `docs/water-road-building.md`.
use core::f64::consts::PI;
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::Mesh;
use formora_core::operation::Result;
use formora_core::terrain::{TerrainData, tile_key};
use formora_core::water_road::MAX_SPLINE_SAMPLES;
use std::collections::BTreeMap;

fn road_invalid(path: impl Into<String>, message: impl Into<String>) -> Error {
    Error::new(Code::RoadInvalidParameter, path, message)
}

/// Evaluates one 2D centripetal Catmull-Rom segment (`alpha = 0.5`) at `u in [0, 1]`.
pub fn centripetal_catmull_rom_2d(
    p0: [f64; 2],
    p1: [f64; 2],
    p2: [f64; 2],
    p3: [f64; 2],
    u: f64,
) -> [f64; 2] {
    let dt = |a: [f64; 2], b: [f64; 2]| -> f64 {
        let d = libm::hypot(b[0] - a[0], b[1] - a[1]);
        libm::sqrt(d).max(1e-6)
    };
    let t0 = 0.0;
    let t1 = t0 + dt(p0, p1);
    let t2 = t1 + dt(p1, p2);
    let t3 = t2 + dt(p2, p3);
    let t = t1 + u * (t2 - t1);

    let lerp2 = |a: [f64; 2], b: [f64; 2], ta: f64, tb: f64| -> [f64; 2] {
        let span = tb - ta;
        if span.abs() <= 1e-18 {
            return a;
        }
        let w0 = (tb - t) / span;
        let w1 = (t - ta) / span;
        [a[0] * w0 + b[0] * w1, a[1] * w0 + b[1] * w1]
    };

    let a1 = lerp2(p0, p1, t0, t1);
    let a2 = lerp2(p1, p2, t1, t2);
    let a3 = lerp2(p2, p3, t2, t3);
    let b1 = lerp2(a1, a2, t0, t2);
    let b2 = lerp2(a2, a3, t1, t3);
    lerp2(b1, b2, t1, t2)
}

/// Evaluates one 3D centripetal Catmull-Rom segment (`alpha = 0.5`) at `u in [0, 1]`.
pub fn centripetal_catmull_rom_3d(
    p0: [f64; 3],
    p1: [f64; 3],
    p2: [f64; 3],
    p3: [f64; 3],
    u: f64,
) -> [f64; 3] {
    let dt = |a: [f64; 3], b: [f64; 3]| -> f64 {
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let dz = b[2] - a[2];
        let d = libm::sqrt(dx * dx + dy * dy + dz * dz);
        libm::sqrt(d).max(1e-6)
    };
    let t0 = 0.0;
    let t1 = t0 + dt(p0, p1);
    let t2 = t1 + dt(p1, p2);
    let t3 = t2 + dt(p2, p3);
    let t = t1 + u * (t2 - t1);

    let lerp3 = |a: [f64; 3], b: [f64; 3], ta: f64, tb: f64| -> [f64; 3] {
        let span = tb - ta;
        if span.abs() <= 1e-18 {
            return a;
        }
        let w0 = (tb - t) / span;
        let w1 = (t - ta) / span;
        [
            a[0] * w0 + b[0] * w1,
            a[1] * w0 + b[1] * w1,
            a[2] * w0 + b[2] * w1,
        ]
    };

    let a1 = lerp3(p0, p1, t0, t1);
    let a2 = lerp3(p1, p2, t1, t2);
    let a3 = lerp3(p2, p3, t2, t3);
    let b1 = lerp3(a1, a2, t0, t2);
    let b2 = lerp3(a2, a3, t1, t3);
    lerp3(b1, b2, t1, t2)
}

/// Samples a 3D centripetal Catmull-Rom centerline with reflected phantom endpoints.
pub fn sample_catmull_rom(points: &[[f64; 3]], target_step_m: f64) -> Result<Vec<[f64; 3]>> {
    if points.len() < 2 {
        return Err(road_invalid(
            "/points",
            "road requires at least 2 control points",
        ));
    }
    for (i, p) in points.iter().enumerate() {
        if !p.iter().all(|v| v.is_finite()) {
            return Err(road_invalid(
                format!("/points/{i}"),
                "road control point coordinates must be finite",
            ));
        }
    }
    for i in 0..points.len() - 1 {
        let d = libm::hypot(
            points[i + 1][0] - points[i][0],
            points[i + 1][1] - points[i][1],
        );
        if d <= 1e-9 {
            return Err(road_invalid(
                format!("/points/{}", i + 1),
                "consecutive road control points must have distinct XY positions",
            ));
        }
    }

    let n = points.len();
    let step = target_step_m.max(0.5);
    let subdiv_budget = (MAX_SPLINE_SAMPLES - 1) / (n - 1);
    if subdiv_budget == 0 {
        return Err(road_invalid(
            "/points",
            "road has too many control points for spline sampling limit",
        ));
    }

    let mut out = Vec::new();
    for seg in 0..n - 1 {
        let chord = libm::hypot(
            points[seg + 1][0] - points[seg][0],
            points[seg + 1][1] - points[seg][1],
        );
        let subdivs = ((libm::ceil(chord / step) as usize).max(16)).min(subdiv_budget);
        let p0 = if seg == 0 {
            [
                2.0 * points[0][0] - points[1][0],
                2.0 * points[0][1] - points[1][1],
                2.0 * points[0][2] - points[1][2],
            ]
        } else {
            points[seg - 1]
        };
        let p1 = points[seg];
        let p2 = points[seg + 1];
        let p3 = if seg + 2 >= n {
            [
                2.0 * points[n - 1][0] - points[n - 2][0],
                2.0 * points[n - 1][1] - points[n - 2][1],
                2.0 * points[n - 1][2] - points[n - 2][2],
            ]
        } else {
            points[seg + 2]
        };

        let start_k = usize::from(seg > 0);
        for k in start_k..=subdivs {
            let u = (k as f64) / (subdivs as f64);
            out.push(centripetal_catmull_rom_3d(p0, p1, p2, p3, u));
        }
    }
    Ok(out)
}

/// Builds a quad ribbon mesh along `centerline` and returns `(mesh, centerline_length_m, projected_area_m2)`.
pub fn build_ribbon_mesh(centerline: &[[f64; 3]], width_m: f64) -> Result<(Mesh, f64, f64)> {
    if centerline.len() < 2 {
        return Err(road_invalid(
            "/points",
            "spline centerline must contain at least 2 points",
        ));
    }
    if !width_m.is_finite() || width_m <= 0.0 {
        return Err(road_invalid(
            "/width_m",
            "width_m must be finite and positive",
        ));
    }

    let half_w = width_m * 0.5;
    let n = centerline.len();
    let mut positions = Vec::with_capacity(n * 2);
    let mut length_m = 0.0_f64;

    for i in 0..n {
        if i > 0 {
            length_m += libm::hypot(
                centerline[i][0] - centerline[i - 1][0],
                centerline[i][1] - centerline[i - 1][1],
            );
        }
        let dir = if i == 0 {
            [
                centerline[1][0] - centerline[0][0],
                centerline[1][1] - centerline[0][1],
            ]
        } else if i + 1 == n {
            [
                centerline[n - 1][0] - centerline[n - 2][0],
                centerline[n - 1][1] - centerline[n - 2][1],
            ]
        } else {
            let a = [
                centerline[i][0] - centerline[i - 1][0],
                centerline[i][1] - centerline[i - 1][1],
            ];
            let b = [
                centerline[i + 1][0] - centerline[i][0],
                centerline[i + 1][1] - centerline[i][1],
            ];
            let la = libm::hypot(a[0], a[1]).max(1e-12);
            let lb = libm::hypot(b[0], b[1]).max(1e-12);
            [a[0] / la + b[0] / lb, a[1] / la + b[1] / lb]
        };
        let dlen = libm::hypot(dir[0], dir[1]);
        let (tx, ty) = if dlen > 1e-12 {
            (dir[0] / dlen, dir[1] / dlen)
        } else {
            (1.0, 0.0)
        };
        let nx = -ty;
        let ny = tx;
        let p = centerline[i];
        positions.push([p[0] - nx * half_w, p[1] - ny * half_w, p[2]]);
        positions.push([p[0] + nx * half_w, p[1] + ny * half_w, p[2]]);
    }

    let mut faces = Vec::with_capacity(n - 1);
    let mut projected_area_m2 = 0.0_f64;
    for i in 0..n - 1 {
        let a = (i * 2) as u32;
        let b = a + 1;
        let c = a + 3;
        let d = a + 2;
        faces.push([a, b, c, d]);
        let pa = positions[a as usize];
        let pb = positions[b as usize];
        let pc = positions[c as usize];
        let pd = positions[d as usize];
        let cross2 = |u: [f64; 3], v: [f64; 3], w: [f64; 3]| -> f64 {
            ((v[0] - u[0]) * (w[1] - u[1]) - (v[1] - u[1]) * (w[0] - u[0])).abs()
        };
        projected_area_m2 += 0.5 * (cross2(pa, pb, pc) + cross2(pa, pc, pd));
    }

    let mesh = Mesh::from_faces(&positions, &faces)
        .map_err(|e| road_invalid("", format!("failed to build road ribbon mesh: {e}")))?;
    Ok((mesh, length_m, projected_area_m2))
}

/// Computes `(horizontal_dist, interpolated_z)` from world `(x, y)` to the nearest point on `centerline`.
pub fn closest_on_polyline(centerline: &[[f64; 3]], x: f64, y: f64) -> (f64, f64) {
    let mut best_d_sq = f64::INFINITY;
    let mut best_z = centerline[0][2];
    for w in centerline.windows(2) {
        let a = w[0];
        let b = w[1];
        let abx = b[0] - a[0];
        let aby = b[1] - a[1];
        let len_sq = abx * abx + aby * aby;
        let t = if len_sq <= 1e-24 {
            0.0
        } else {
            (((x - a[0]) * abx + (y - a[1]) * aby) / len_sq).clamp(0.0, 1.0)
        };
        let cx = a[0] + t * abx;
        let cy = a[1] + t * aby;
        let dx = x - cx;
        let dy = y - cy;
        let d_sq = dx * dx + dy * dy;
        if d_sq < best_d_sq {
            best_d_sq = d_sq;
            best_z = a[2] + t * (b[2] - a[2]);
        }
    }
    (libm::sqrt(best_d_sq), best_z)
}

/// Simplifies a 2D polyline using iterative Ramer-Douglas-Peucker with perpendicular tolerance `epsilon`.
pub fn simplify_polyline_2d(points: &[[f64; 2]], epsilon: f64) -> Vec<[f64; 2]> {
    if points.len() <= 2 {
        return points.to_vec();
    }
    let eps_sq = epsilon * epsilon;
    let mut keep = vec![false; points.len()];
    keep[0] = true;
    keep[points.len() - 1] = true;
    let mut stack = vec![(0_usize, points.len() - 1)];

    while let Some((lo, hi)) = stack.pop() {
        if hi <= lo + 1 {
            continue;
        }
        let a = points[lo];
        let b = points[hi];
        let abx = b[0] - a[0];
        let aby = b[1] - a[1];
        let len_sq = abx * abx + aby * aby;
        let mut max_d_sq = -1.0_f64;
        let mut split = lo;
        for (idx, p) in points.iter().enumerate().take(hi).skip(lo + 1) {
            let d_sq = if len_sq <= 1e-24 {
                let dx = p[0] - a[0];
                let dy = p[1] - a[1];
                dx * dx + dy * dy
            } else {
                let t = (((p[0] - a[0]) * abx + (p[1] - a[1]) * aby) / len_sq).clamp(0.0, 1.0);
                let dx = p[0] - (a[0] + t * abx);
                let dy = p[1] - (a[1] + t * aby);
                dx * dx + dy * dy
            };
            if d_sq > max_d_sq {
                max_d_sq = d_sq;
                split = idx;
            }
        }
        if max_d_sq > eps_sq && split > lo && split < hi {
            keep[split] = true;
            stack.push((lo, split));
            stack.push((split, hi));
        }
    }

    points
        .iter()
        .enumerate()
        .filter_map(|(i, &p)| keep[i].then_some(p))
        .collect()
}

/// Computes the world-space XY bounding box of `centerline` expanded by `pad_m`.
fn polyline_bounds(centerline: &[[f64; 3]], pad_m: f64) -> [f64; 4] {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in centerline {
        min_x = min_x.min(p[0]);
        min_y = min_y.min(p[1]);
        max_x = max_x.max(p[0]);
        max_y = max_y.max(p[1]);
    }
    [min_x - pad_m, min_y - pad_m, max_x + pad_m, max_y + pad_m]
}

/// Builds per-tile `f32` height deltas for the dedicated road layer relative to all other layers.
pub fn compute_road_layer_tiles(
    terrain: &TerrainData,
    exclude_layer_name: &str,
    centerline: &[[f64; 3]],
    width_m: f64,
    falloff_m: f64,
    read_asset: &impl Fn(&formora_core::project::AssetId) -> Result<std::sync::Arc<[u8]>>,
) -> Result<BTreeMap<String, Vec<f32>>> {
    let half_w = width_m * 0.5;
    let outer_r = half_w + falloff_m;
    let flat_margin = if falloff_m > 0.0 {
        (terrain.spacing_m * 1.5).min(falloff_m * 0.75)
    } else {
        0.0
    };
    let flat_r = half_w + flat_margin;
    let blend_span = (outer_r - flat_r).max(1e-12);

    let [bmin_x, bmin_y, bmax_x, bmax_y] = polyline_bounds(centerline, outer_r + terrain.spacing_m);
    let origin = terrain.origin();
    let spacing = terrain.spacing_m;
    let total = terrain.total_samples as usize;
    let ts = terrain.tile_samples as usize;
    let tq = terrain.tile_quads() as usize;
    let tps = terrain.tiles_per_side;
    let n_tile = terrain.samples_per_tile();

    let max_g = (total - 1) as isize;
    let gx0_raw = libm::floor((bmin_x - origin[0]) / spacing) as isize;
    let gx1_raw = libm::ceil((bmax_x - origin[0]) / spacing) as isize;
    let gy0_raw = libm::floor((bmin_y - origin[1]) / spacing) as isize;
    let gy1_raw = libm::ceil((bmax_y - origin[1]) / spacing) as isize;

    if gx1_raw < 0 || gy1_raw < 0 || gx0_raw > max_g || gy0_raw > max_g {
        return Ok(BTreeMap::new());
    }

    let gx_lo = gx0_raw.clamp(0, max_g) as usize;
    let gx_hi = gx1_raw.clamp(0, max_g) as usize;
    let gy_lo = gy0_raw.clamp(0, max_g) as usize;
    let gy_hi = gy1_raw.clamp(0, max_g) as usize;

    let tx_lo = (gx_lo / tq).min((tps - 1) as usize) as u32;
    let tx_hi = (gx_hi / tq).min((tps - 1) as usize) as u32;
    let ty_lo = (gy_lo / tq).min((tps - 1) as usize) as u32;
    let ty_hi = (gy_hi / tq).min((tps - 1) as usize) as u32;

    // Pre-bucket spline segments into coarse tile bins so distant tiles stay O(1).
    // Expand by half a grid step so both tiles sharing an interior seam vertex evaluate
    // identical candidate segments even when `falloff_m == 0.0`.
    let bucket_r = outer_r + spacing * 0.5;
    let tile_world_m = (tq as f64) * spacing;
    let mut tile_segs: BTreeMap<(u32, u32), Vec<[[f64; 3]; 2]>> = BTreeMap::new();
    for w in centerline.windows(2) {
        let sx0 = w[0][0].min(w[1][0]) - bucket_r;
        let sx1 = w[0][0].max(w[1][0]) + bucket_r;
        let sy0 = w[0][1].min(w[1][1]) - bucket_r;
        let sy1 = w[0][1].max(w[1][1]) + bucket_r;
        let stx0 = (libm::floor((sx0 - origin[0]) / tile_world_m) as isize)
            .clamp(tx_lo as isize, tx_hi as isize) as u32;
        let stx1 = (libm::floor((sx1 - origin[0]) / tile_world_m) as isize)
            .clamp(tx_lo as isize, tx_hi as isize) as u32;
        let sty0 = (libm::floor((sy0 - origin[1]) / tile_world_m) as isize)
            .clamp(ty_lo as isize, ty_hi as isize) as u32;
        let sty1 = (libm::floor((sy1 - origin[1]) / tile_world_m) as isize)
            .clamp(ty_lo as isize, ty_hi as isize) as u32;
        for ty in sty0..=sty1 {
            for tx in stx0..=stx1 {
                tile_segs.entry((tx, ty)).or_default().push([w[0], w[1]]);
            }
        }
    }

    let mut out_tiles = BTreeMap::new();
    for ((tx, ty), segs) in tile_segs {
        let key = tile_key(tx, ty);
        // Sum all non-road height layers in f64 so leveling hits exact road_z.
        let mut other_h = vec![0.0_f64; n_tile];
        for layer in &terrain.height_layers {
            if layer.name == exclude_layer_name {
                continue;
            }
            let Some(hash) = layer.tiles.get(&key) else {
                continue;
            };
            let id: formora_core::project::AssetId = hash.parse()?;
            let bytes = read_asset(&id)?;
            let vals = crate::grid::decode_tile(&bytes, n_tile, &format!("{}/{key}", layer.name))?;
            for (dst, &src) in other_h.iter_mut().zip(&vals) {
                *dst += f64::from(src);
            }
        }

        let gx_base = (tx as usize) * tq;
        let gy_base = (ty as usize) * tq;
        let mut delta_tile = vec![0.0_f32; n_tile];
        let mut any_nonzero = false;

        for ly in 0..ts {
            let wy = origin[1] + ((gy_base + ly) as f64) * spacing;
            let row = ly * ts;
            for lx in 0..ts {
                let wx = origin[0] + ((gx_base + lx) as f64) * spacing;
                let mut best_d_sq = f64::INFINITY;
                let mut best_z = 0.0_f64;
                for seg in &segs {
                    let a = seg[0];
                    let b = seg[1];
                    let abx = b[0] - a[0];
                    let aby = b[1] - a[1];
                    let len_sq = abx * abx + aby * aby;
                    let t = if len_sq <= 1e-24 {
                        0.0
                    } else {
                        (((wx - a[0]) * abx + (wy - a[1]) * aby) / len_sq).clamp(0.0, 1.0)
                    };
                    let dx = wx - (a[0] + t * abx);
                    let dy = wy - (a[1] + t * aby);
                    let d_sq = dx * dx + dy * dy;
                    if d_sq < best_d_sq {
                        best_d_sq = d_sq;
                        best_z = a[2] + t * (b[2] - a[2]);
                    }
                }
                let d = libm::sqrt(best_d_sq);
                let weight = if d <= flat_r {
                    1.0
                } else if d < outer_r && falloff_m > 0.0 {
                    let t = ((d - flat_r) / blend_span).clamp(0.0, 1.0);
                    0.5 * (1.0 + libm::cos(PI * t))
                } else {
                    0.0
                };
                if weight > 0.0 {
                    let delta = (best_z - other_h[row + lx]) * weight;
                    if delta.is_finite() && delta != 0.0 {
                        delta_tile[row + lx] = delta as f32;
                        any_nonzero = true;
                    }
                }
            }
        }

        if any_nonzero {
            out_tiles.insert(key, delta_tile);
        }
    }

    Ok(out_tiles)
}
