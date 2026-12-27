//! Deep-water Gerstner waves, spline rivers, and water surface meshes.
//! See `docs/water-road-building.md`.
use core::f64::consts::PI;
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::Mesh;
use formora_core::operation::Result;
use formora_core::water_road::{
    DEFAULT_RIVER_WIDTH_M, GRAVITY_MPS2, MAX_SPLINE_SAMPLES, MAX_WAVES, WaveDoc,
};

/// Validated Gerstner wave component ready for deterministic evaluation.
#[derive(Debug, Clone, Copy)]
pub struct CompiledWave {
    pub k: f64,
    pub omega: f64,
    pub amplitude_m: f64,
    pub dir: [f64; 2],
    pub steepness: f64,
    pub phase_radians: f64,
    pub length_m: f64,
}

impl CompiledWave {
    /// Period in seconds (`2 * pi / omega`).
    pub fn period_s(&self) -> f64 {
        (2.0 * PI) / self.omega
    }
}

fn water_invalid(path: impl Into<String>, message: impl Into<String>) -> Error {
    Error::new(Code::WaterInvalidParameter, path, message)
}

/// Validates wave parameters and checks Gerstner self-intersection steepness bounds.
pub fn compile_waves(waves: &[WaveDoc]) -> Result<Vec<CompiledWave>> {
    if waves.len() > MAX_WAVES {
        return Err(water_invalid(
            "/waves",
            format!("wave count {} exceeds maximum {MAX_WAVES}", waves.len()),
        )
        .hint("supply at most 32 waves"));
    }

    let mut parsed = Vec::with_capacity(waves.len());
    let mut explicit_steep_sum = 0.0_f64;
    let mut default_steep_sum = 0.0_f64;

    for (i, w) in waves.iter().enumerate() {
        let base_path = format!("/waves/{i}");
        if !w.length_m.is_finite() || w.length_m <= 0.0 {
            return Err(water_invalid(
                format!("{base_path}/length_m"),
                "length_m must be finite and positive",
            ));
        }
        if !w.amplitude_m.is_finite() || w.amplitude_m < 0.0 {
            return Err(water_invalid(
                format!("{base_path}/amplitude_m"),
                "amplitude_m must be finite and non-negative",
            ));
        }
        if !w.direction_degrees.is_finite() {
            return Err(water_invalid(
                format!("{base_path}/direction_degrees"),
                "direction_degrees must be finite",
            ));
        }
        if !w.phase_radians.is_finite() {
            return Err(water_invalid(
                format!("{base_path}/phase_radians"),
                "phase_radians must be finite",
            ));
        }
        if let Some(q) = w.steepness {
            if !q.is_finite() || q < 0.0 {
                return Err(water_invalid(
                    format!("{base_path}/steepness"),
                    "steepness must be finite and non-negative",
                ));
            }
        }

        let k = (2.0 * PI) / w.length_m;
        let omega = libm::sqrt(GRAVITY_MPS2 * k);
        let ka = k * w.amplitude_m;
        if !k.is_finite() || !omega.is_finite() || !ka.is_finite() {
            return Err(water_invalid(
                format!("{base_path}/length_m"),
                format!(
                    "wave {i} wavelength {} produces non-finite dispersion values",
                    w.length_m
                ),
            ));
        }
        if ka > 1.0 {
            return Err(Error::new(
                Code::WaterWaveTooSteep,
                format!("{base_path}/amplitude_m"),
                format!("wave {i} has k*amplitude = {ka:.4} > 1.0, causing self-intersection"),
            )
            .hint("reduce amplitude_m or increase length_m"));
        }

        let rad = w.direction_degrees * (PI / 180.0);
        let dir = [libm::cos(rad), libm::sin(rad)];

        if let Some(q) = w.steepness {
            explicit_steep_sum += q * ka;
            parsed.push((
                k,
                omega,
                w.amplitude_m,
                dir,
                Some(q),
                w.phase_radians,
                w.length_m,
            ));
        } else {
            default_steep_sum += 0.5 * ka;
            parsed.push((
                k,
                omega,
                w.amplitude_m,
                dir,
                None,
                w.phase_radians,
                w.length_m,
            ));
        }
    }

    if explicit_steep_sum > 1.0 {
        return Err(Error::new(
            Code::WaterWaveTooSteep,
            "/waves",
            format!(
                "explicit Gerstner steepness sum {explicit_steep_sum:.4} exceeds 1.0 and would self-intersect"
            ),
        )
        .hint("reduce wave steepness or amplitude_m"));
    }

    let remaining = (1.0 - explicit_steep_sum).max(0.0);
    let default_q = if default_steep_sum > remaining && default_steep_sum > 0.0 {
        0.5 * (remaining / default_steep_sum)
    } else {
        0.5
    };

    let mut out = Vec::with_capacity(parsed.len());
    let mut total_steep = 0.0_f64;
    for (k, omega, amplitude_m, dir, opt_q, phase_radians, length_m) in parsed {
        let steepness = if amplitude_m == 0.0 {
            0.0
        } else {
            opt_q.unwrap_or(default_q)
        };
        total_steep += steepness * k * amplitude_m;
        out.push(CompiledWave {
            k,
            omega,
            amplitude_m,
            dir,
            steepness,
            phase_radians,
            length_m,
        });
    }

    if total_steep > 1.0 + 1e-12 {
        return Err(Error::new(
            Code::WaterWaveTooSteep,
            "/waves",
            format!("total Gerstner steepness sum {total_steep:.4} exceeds 1.0"),
        )
        .hint("reduce wave steepness or amplitude_m"));
    }

    Ok(out)
}

/// Returns the period (in seconds) of the highest-amplitude active wave, if any.
pub fn dominant_period_s(waves: &[CompiledWave]) -> Option<f64> {
    waves
        .iter()
        .filter(|w| w.amplitude_m > 0.0)
        .max_by(|a, b| a.amplitude_m.total_cmp(&b.amplitude_m))
        .map(CompiledWave::period_s)
}

/// Evaluates displaced position and upward unit normal at rest position `(x0, y0)` and time `t`.
fn eval_gerstner_at_rest(
    level_m: f64,
    waves: &[CompiledWave],
    x0: f64,
    y0: f64,
    time_s: f64,
) -> ([f64; 3], [f64; 3], [[f64; 2]; 2]) {
    let mut x = x0;
    let mut y = y0;
    let mut z = level_m;
    let mut dxdx0 = 1.0_f64;
    let mut dxdy0 = 0.0_f64;
    let mut dydy0 = 1.0_f64;
    let mut dzdx0 = 0.0_f64;
    let mut dzdy0 = 0.0_f64;

    for w in waves {
        if w.amplitude_m == 0.0 {
            continue;
        }
        let theta = w.k * (w.dir[0] * x0 + w.dir[1] * y0) - w.omega * time_s + w.phase_radians;
        let s = libm::sin(theta);
        let c = libm::cos(theta);
        let qa = w.steepness * w.amplitude_m;
        let qka = w.steepness * w.k * w.amplitude_m;
        let ka = w.k * w.amplitude_m;

        x -= qa * w.dir[0] * s;
        y -= qa * w.dir[1] * s;
        z += w.amplitude_m * c;

        dxdx0 -= qka * w.dir[0] * w.dir[0] * c;
        dxdy0 -= qka * w.dir[0] * w.dir[1] * c;
        dydy0 -= qka * w.dir[1] * w.dir[1] * c;
        dzdx0 -= ka * w.dir[0] * s;
        dzdy0 -= ka * w.dir[1] * s;
    }

    // Tangent vectors T = [dxdx0, dxdy0, dzdx0], B = [dxdy0, dydy0, dzdy0].
    let nx = dxdy0 * dzdy0 - dzdx0 * dydy0;
    let ny = dzdx0 * dxdy0 - dxdx0 * dzdy0;
    let nz = dxdx0 * dydy0 - dxdy0 * dxdy0;
    let len = libm::sqrt(nx * nx + ny * ny + nz * nz);
    let normal = if len > 1e-18 && len.is_finite() {
        [nx / len, ny / len, nz / len]
    } else {
        [0.0, 0.0, 1.0]
    };

    ([x, y, z], normal, [[dxdx0, dxdy0], [dxdy0, dydy0]])
}

/// Samples exact height and unit upward normal at world `(wx, wy)` and `time_s` using
/// 2D Newton inversion of the Gerstner horizontal displacement field.
pub fn sample_gerstner(
    level_m: f64,
    waves: &[CompiledWave],
    wx: f64,
    wy: f64,
    time_s: f64,
) -> (f64, [f64; 3]) {
    let has_active = waves.iter().any(|w| w.amplitude_m > 0.0);
    if !has_active {
        return (level_m, [0.0, 0.0, 1.0]);
    }
    let has_horiz = waves
        .iter()
        .any(|w| w.amplitude_m > 0.0 && w.steepness > 0.0);
    if !has_horiz {
        let (pos, normal, _) = eval_gerstner_at_rest(level_m, waves, wx, wy, time_s);
        return (pos[2], normal);
    }

    let mut x0 = wx;
    let mut y0 = wy;
    let mut last_z = level_m;
    let mut last_n = [0.0, 0.0, 1.0];

    for _ in 0..24 {
        let (pos, normal, jac) = eval_gerstner_at_rest(level_m, waves, x0, y0, time_s);
        last_z = pos[2];
        last_n = normal;
        let rx = pos[0] - wx;
        let ry = pos[1] - wy;
        if libm::hypot(rx, ry) <= 1e-12 {
            break;
        }
        let det = jac[0][0] * jac[1][1] - jac[0][1] * jac[1][0];
        if det.abs() <= 1e-9 || !det.is_finite() {
            x0 -= 0.5 * rx;
            y0 -= 0.5 * ry;
        } else {
            let inv_det = 1.0 / det;
            let step_x = (jac[1][1] * rx - jac[0][1] * ry) * inv_det;
            let step_y = (-jac[1][0] * rx + jac[0][0] * ry) * inv_det;
            x0 -= step_x;
            y0 -= step_y;
        }
    }

    (last_z, last_n)
}

/// Evaluates monotone cubic Hermite interpolation (Fritsch-Carlson) for a 1D non-increasing sequence.
fn eval_monotone_z(zs: &[f64], ts: &[f64], seg: usize, u: f64) -> f64 {
    let n = zs.len();
    let h = ts[seg + 1] - ts[seg];
    if h <= 1e-18 {
        return zs[seg];
    }
    let secant = |i: usize| -> f64 {
        let hi = ts[i + 1] - ts[i];
        if hi <= 1e-18 {
            0.0
        } else {
            (zs[i + 1] - zs[i]) / hi
        }
    };
    let slope_at = |i: usize| -> f64 {
        if i == 0 {
            secant(0)
        } else if i + 1 == n {
            secant(n - 2)
        } else {
            let d0 = secant(i - 1);
            let d1 = secant(i);
            if d0 * d1 <= 0.0 {
                0.0
            } else {
                // Weighted harmonic mean guarantees strict monotonicity without overshoot.
                let h0 = ts[i] - ts[i - 1];
                let h1 = ts[i + 1] - ts[i];
                let w1 = 2.0 * h1 + h0;
                let w2 = h1 + 2.0 * h0;
                (w1 + w2) / (w1 / d0 + w2 / d1)
            }
        }
    };

    let m0 = slope_at(seg);
    let m1 = slope_at(seg + 1);
    let u2 = u * u;
    let u3 = u2 * u;
    let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
    let h10 = u3 - 2.0 * u2 + u;
    let h01 = -2.0 * u3 + 3.0 * u2;
    let h11 = u3 - u2;
    h00 * zs[seg] + h10 * h * m0 + h01 * zs[seg + 1] + h11 * h * m1
}

/// Validates and samples a river spline using centripetal Catmull-Rom in XY and monotone cubic
/// Hermite in Z. Rejects any uphill rise (`z_next > z_prev + 1e-9`) with `water.uphill`.
pub fn sample_river_centerline(points: &[[f64; 3]]) -> Result<Vec<[f64; 3]>> {
    if points.len() < 2 {
        return Err(water_invalid(
            "/points",
            "river requires at least 2 control points",
        ));
    }
    for (i, p) in points.iter().enumerate() {
        if !p.iter().all(|v| v.is_finite()) {
            return Err(water_invalid(
                format!("/points/{i}"),
                "river control point coordinates must be finite",
            ));
        }
    }
    for i in 0..points.len() - 1 {
        let d = libm::hypot(
            points[i + 1][0] - points[i][0],
            points[i + 1][1] - points[i][1],
        );
        if d <= 1e-9 {
            return Err(water_invalid(
                format!("/points/{}", i + 1),
                "consecutive river control points must have distinct XY positions",
            ));
        }
        if points[i + 1][2] > points[i][2] + 1e-9 {
            return Err(Error::new(
                Code::WaterUphill,
                format!("/points/{}", i + 1),
                format!(
                    "river rises downstream from z={} to z={} at control point {}",
                    points[i][2],
                    points[i + 1][2],
                    i + 1
                ),
            )
            .hint(
                "ensure river control point elevations are non-increasing along flow direction",
            ));
        }
    }

    let n = points.len();
    let xy_pts: Vec<[f64; 2]> = points.iter().map(|p| [p[0], p[1]]).collect();
    let zs: Vec<f64> = points.iter().map(|p| p[2]).collect();
    let mut cum_t = Vec::with_capacity(n);
    cum_t.push(0.0_f64);
    for i in 0..n - 1 {
        let d = libm::hypot(
            xy_pts[i + 1][0] - xy_pts[i][0],
            xy_pts[i + 1][1] - xy_pts[i][1],
        );
        cum_t.push(cum_t[i] + d);
    }

    let subdiv_budget = (MAX_SPLINE_SAMPLES - 1) / (n - 1);
    if subdiv_budget == 0 {
        return Err(water_invalid(
            "/points",
            "river has too many control points for spline sampling limit",
        ));
    }

    let mut samples = Vec::new();
    for seg in 0..n - 1 {
        let chord = cum_t[seg + 1] - cum_t[seg];
        let subdivs = ((libm::ceil(chord / 2.0) as usize).max(16)).min(subdiv_budget);
        let p0 = if seg == 0 {
            [
                2.0 * xy_pts[0][0] - xy_pts[1][0],
                2.0 * xy_pts[0][1] - xy_pts[1][1],
            ]
        } else {
            xy_pts[seg - 1]
        };
        let p1 = xy_pts[seg];
        let p2 = xy_pts[seg + 1];
        let p3 = if seg + 2 >= n {
            [
                2.0 * xy_pts[n - 1][0] - xy_pts[n - 2][0],
                2.0 * xy_pts[n - 1][1] - xy_pts[n - 2][1],
            ]
        } else {
            xy_pts[seg + 2]
        };

        let start_k = usize::from(seg > 0);
        for k in start_k..=subdivs {
            let u = (k as f64) / (subdivs as f64);
            let xy = crate::road::centripetal_catmull_rom_2d(p0, p1, p2, p3, u);
            let z = eval_monotone_z(&zs, &cum_t, seg, u);
            samples.push([xy[0], xy[1], z]);
        }
    }

    // Final safety check: spline elevation must never rise downstream.
    for i in 0..samples.len() - 1 {
        if samples[i + 1][2] > samples[i][2] + 1e-9 {
            return Err(Error::new(
                Code::WaterUphill,
                "/points",
                format!(
                    "river spline rises downstream from z={} to z={} at sample {}",
                    samples[i][2],
                    samples[i + 1][2],
                    i + 1
                ),
            )
            .hint("ensure river elevations decrease monotonically along flow direction"));
        }
    }

    Ok(samples)
}

/// Samples a river's height and upward normal at world `(wx, wy)` by projecting onto its centerline.
pub fn sample_river_point(points: &[[f64; 3]], wx: f64, wy: f64) -> Result<(f64, [f64; 3])> {
    let line = sample_river_centerline(points)?;
    let mut best_dist_sq = f64::INFINITY;
    let mut best_z = line[0][2];
    let mut best_n = [0.0, 0.0, 1.0];
    for w in line.windows(2) {
        let a = w[0];
        let b = w[1];
        let abx = b[0] - a[0];
        let aby = b[1] - a[1];
        let len_sq = abx * abx + aby * aby;
        if len_sq <= 1e-24 {
            continue;
        }
        let t = (((wx - a[0]) * abx + (wy - a[1]) * aby) / len_sq).clamp(0.0, 1.0);
        let cx = a[0] + t * abx;
        let cy = a[1] + t * aby;
        let dx = wx - cx;
        let dy = wy - cy;
        let d_sq = dx * dx + dy * dy;
        if d_sq < best_dist_sq {
            best_dist_sq = d_sq;
            best_z = a[2] + t * (b[2] - a[2]);
            let len_xy = libm::sqrt(len_sq);
            let dz_ds = (b[2] - a[2]) / len_xy;
            let tx = abx / len_xy;
            let ty = aby / len_xy;
            let nx = -dz_ds * tx;
            let ny = -dz_ds * ty;
            let nz = 1.0;
            let nlen = libm::sqrt(nx * nx + ny * ny + nz * nz);
            best_n = [nx / nlen, ny / nlen, nz / nlen];
        }
    }
    Ok((best_z, best_n))
}

/// Builds a subdivided horizontal water surface mesh across `bounds` evaluated at `t = 0.0`.
pub fn build_sheet_mesh(bounds: [f64; 4], level_m: f64, waves: &[CompiledWave]) -> Result<Mesh> {
    let [min_x, min_y, max_x, max_y] = bounds;
    let segs: usize = 16;
    let mut positions = Vec::with_capacity((segs + 1) * (segs + 1));
    for iy in 0..=segs {
        let vy = (iy as f64) / (segs as f64);
        let y = min_y + (max_y - min_y) * vy;
        for ix in 0..=segs {
            let vx = (ix as f64) / (segs as f64);
            let x = min_x + (max_x - min_x) * vx;
            let (z, _) = sample_gerstner(level_m, waves, x, y, 0.0);
            positions.push([x, y, z]);
        }
    }
    let row = (segs + 1) as u32;
    let mut faces = Vec::with_capacity(segs * segs);
    for iy in 0..segs as u32 {
        for ix in 0..segs as u32 {
            let a = iy * row + ix;
            let b = a + 1;
            let c = b + row;
            let d = a + row;
            faces.push([a, b, c, d]);
        }
    }
    Mesh::from_faces(&positions, &faces)
        .map_err(|e| water_invalid("", format!("failed to build water mesh: {e}")))
}

/// Builds a river quad ribbon mesh along `centerline` with `width_m`.
pub fn build_river_mesh(centerline: &[[f64; 3]], width_m: Option<f64>) -> Result<(Mesh, f64)> {
    let w = width_m.unwrap_or(DEFAULT_RIVER_WIDTH_M);
    if !w.is_finite() || w <= 0.0 {
        return Err(water_invalid(
            "/width_m",
            "width_m must be finite and positive",
        ));
    }
    let (mesh, len, _) =
        crate::road::build_ribbon_mesh(centerline, w).map_err(|e| water_invalid("", e.message))?;
    Ok((mesh, len))
}
