//! Clean-room deterministic Structure-from-Motion (SfM) camera solver.
//!
//! Pipeline:
//! 1. Validate >= 8 tracks spanning >= 2 frames (`tracking.not_enough_tracks`).
//! 2. Reject stationary cameras and pure rotations (`tracking.degenerate_motion`).
//! 3. Seeded RANSAC (`SplitMix64`) Hartley-normalized 8-point Essential matrix + 4-pose chirality.
//! 4. Incremental frame registration via seeded RANSAC PnP (normalized 6-point DLT + pose LM).
//! 5. Global Levenberg-Marquardt Bundle Adjustment with Schur complement, Huber loss,
//!    outlier track rejection, and final L2 inlier polish.
//!
//! Internal camera frame uses standard CV axes (`+X` right, `+Y` down, `+Z` forward).
//! Conversion to Formora camera axes (`+X` right, `+Y` up, `-Z` forward) applies the proper
//! rotation `S = diag(1, -1, -1)` (`det(S) = +1`).
//! All transcendental math uses `libm`; all iteration uses `BTreeMap`/`BTreeSet`.
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use formora_core::tracking_mask::{
    CameraSolution, MIN_SOLVE_TRACKS, SolvedCameraFrame, SolvedPoint3D, Track2D, canon_f64,
};
use nalgebra::{DMatrix, Matrix3, Matrix6, Vector3, Vector6};
use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::PI;

const MIN_PARALLAX_DEG: f64 = 0.5;
const HUBER_DELTA_PX: f64 = 2.0;

/// Deterministic PRNG (SplitMix64).
#[derive(Clone)]
struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn sample_distinct(&mut self, n: usize, k: usize) -> Vec<usize> {
        let mut picked = Vec::with_capacity(k);
        while picked.len() < k {
            let idx = (self.next_u64() as usize) % n;
            if !picked.contains(&idx) {
                picked.push(idx);
            }
        }
        picked
    }
}

/// Camera pose in internal CV convention: `p_cv = r * X_w + t`.
#[derive(Debug, Clone, Copy)]
struct CvPose {
    r: Matrix3<f64>,
    t: Vector3<f64>,
}

impl CvPose {
    fn identity() -> Self {
        Self {
            r: Matrix3::identity(),
            t: Vector3::zeros(),
        }
    }

    fn center(&self) -> Vector3<f64> {
        -self.r.transpose() * self.t
    }

    fn project_norm(&self, x_w: Vector3<f64>) -> Option<(f64, f64, f64)> {
        let p = self.r * x_w + self.t;
        if p.z <= 1e-6 || !p.z.is_finite() {
            return None;
        }
        Some((p.x / p.z, p.y / p.z, p.z))
    }

    fn compose(&self, delta_w: Vector3<f64>, delta_t: Vector3<f64>) -> Self {
        let dr = so3_exp(delta_w);
        Self {
            r: project_so3(dr * self.r),
            // Matches Jacobian d(p_cam)/d(dw, dt) = [-[p_cam]_x, I]:
            // p_cam' = exp([dw]_x) * (R * X + t) + dt.
            t: dr * self.t + delta_t,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Intrinsics {
    fx: f64,
    fy: f64,
    cx: f64,
    cy: f64,
    k1: f64,
}

impl Intrinsics {
    fn undistort(&self, u: f64, v: f64) -> (f64, f64) {
        let xd = (u - self.cx) / self.fx;
        let yd = (v - self.cy) / self.fy;
        if self.k1 == 0.0 {
            return (xd, yd);
        }
        // Invert r_d = r_u * (1 + k1 * r_u^2) using Newton iterations.
        let rd_sq = xd * xd + yd * yd;
        let rd = libm::sqrt(rd_sq);
        if rd < 1e-12 {
            return (xd, yd);
        }
        let mut ru = rd;
        for _ in 0..8 {
            let ru2 = ru * ru;
            let f = ru * (1.0 + self.k1 * ru2) - rd;
            let fp = 1.0 + 3.0 * self.k1 * ru2;
            if fp.abs() < 1e-12 {
                break;
            }
            ru -= f / fp;
        }
        let scale = ru / rd;
        (xd * scale, yd * scale)
    }
}

fn skew(v: Vector3<f64>) -> Matrix3<f64> {
    Matrix3::new(0.0, -v.z, v.y, v.z, 0.0, -v.x, -v.y, v.x, 0.0)
}

fn so3_exp(w: Vector3<f64>) -> Matrix3<f64> {
    let theta = libm::sqrt(w.dot(&w));
    let k = skew(w);
    if theta < 1e-8 {
        Matrix3::identity() + k + 0.5 * (k * k)
    } else {
        let s = libm::sin(theta) / theta;
        let c = (1.0 - libm::cos(theta)) / (theta * theta);
        Matrix3::identity() + s * k + c * (k * k)
    }
}

fn project_so3(m: Matrix3<f64>) -> Matrix3<f64> {
    let svd = m.svd(true, true);
    let (Some(u), Some(v_t)) = (svd.u, svd.v_t) else {
        return Matrix3::identity();
    };
    let mut r = u * v_t;
    if r.determinant() < 0.0 {
        let mut u_fix = u;
        u_fix.set_column(2, &(-u.column(2)));
        r = u_fix * v_t;
    }
    r
}

/// Convert proper rotation matrix `R_cw` (camera-to-world) to canonical unit quaternion `[x, y, z, w]` (`w >= 0`).
fn mat3_to_quat(r: Matrix3<f64>) -> [f64; 4] {
    let trace = r[(0, 0)] + r[(1, 1)] + r[(2, 2)];
    let (x, y, z, w) = if trace > 0.0 {
        let s = libm::sqrt(trace + 1.0) * 2.0;
        (
            (r[(2, 1)] - r[(1, 2)]) / s,
            (r[(0, 2)] - r[(2, 0)]) / s,
            (r[(1, 0)] - r[(0, 1)]) / s,
            0.25 * s,
        )
    } else if r[(0, 0)] > r[(1, 1)] && r[(0, 0)] > r[(2, 2)] {
        let s = libm::sqrt(1.0 + r[(0, 0)] - r[(1, 1)] - r[(2, 2)]) * 2.0;
        (
            0.25 * s,
            (r[(0, 1)] + r[(1, 0)]) / s,
            (r[(0, 2)] + r[(2, 0)]) / s,
            (r[(2, 1)] - r[(1, 2)]) / s,
        )
    } else if r[(1, 1)] > r[(2, 2)] {
        let s = libm::sqrt(1.0 + r[(1, 1)] - r[(0, 0)] - r[(2, 2)]) * 2.0;
        (
            (r[(0, 1)] + r[(1, 0)]) / s,
            0.25 * s,
            (r[(1, 2)] + r[(2, 1)]) / s,
            (r[(0, 2)] - r[(2, 0)]) / s,
        )
    } else {
        let s = libm::sqrt(1.0 + r[(2, 2)] - r[(0, 0)] - r[(1, 1)]) * 2.0;
        (
            (r[(0, 2)] + r[(2, 0)]) / s,
            (r[(1, 2)] + r[(2, 1)]) / s,
            0.25 * s,
            (r[(1, 0)] - r[(0, 1)]) / s,
        )
    };
    let norm = libm::sqrt(x * x + y * y + z * z + w * w);
    let sign = if w < 0.0 { -1.0 } else { 1.0 };
    if norm <= 1e-12 {
        [0.0, 0.0, 0.0, 1.0]
    } else {
        [
            canon_f64((x / norm) * sign),
            canon_f64((y / norm) * sign),
            canon_f64((z / norm) * sign),
            canon_f64((w / norm) * sign),
        ]
    }
}

fn median(mut vals: Vec<f64>) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let m = vals.len() / 2;
    if vals.len() % 2 == 1 {
        vals[m]
    } else {
        0.5 * (vals[m - 1] + vals[m])
    }
}

type Point2D = (f64, f64);
type PointPair = (Point2D, Point2D);
type IndexedPair = (usize, Point2D, Point2D);
type ValidTrack = (String, BTreeMap<u64, Point2D>);

/// Hartley isotropic normalization of 2D points. Returns `(normalized_pts, T_3x3)`.
fn normalize_2d(pts: &[Point2D]) -> Option<(Vec<Point2D>, Matrix3<f64>)> {
    if pts.is_empty() {
        return None;
    }
    let n = pts.len() as f64;
    let mx = pts.iter().map(|p| p.0).sum::<f64>() / n;
    let my = pts.iter().map(|p| p.1).sum::<f64>() / n;
    let mean_dist = pts
        .iter()
        .map(|p| libm::hypot(p.0 - mx, p.1 - my))
        .sum::<f64>()
        / n;
    if mean_dist < 1e-12 || !mean_dist.is_finite() {
        return None;
    }
    let s = libm::sqrt(2.0) / mean_dist;
    let norm_pts = pts
        .iter()
        .map(|p| ((p.0 - mx) * s, (p.1 - my) * s))
        .collect();
    let t = Matrix3::new(s, 0.0, -s * mx, 0.0, s, -s * my, 0.0, 0.0, 1.0);
    Some((norm_pts, t))
}

/// Normalized 8-point Essential matrix estimator on `>= 8` normalized ray pairs `(p_a, p_b)`.
fn estimate_essential_8pt(pairs: &[PointPair]) -> Option<Matrix3<f64>> {
    if pairs.len() < 8 {
        return None;
    }
    let pts_a: Vec<(f64, f64)> = pairs.iter().map(|p| p.0).collect();
    let pts_b: Vec<(f64, f64)> = pairs.iter().map(|p| p.1).collect();
    let (na, ta) = normalize_2d(&pts_a)?;
    let (nb, tb) = normalize_2d(&pts_b)?;

    // Use at least 9 rows (zero-padded for exactly 8 points) so thin SVD returns a full 9x9 V^T
    // containing the exact nullspace vector corresponding to singular value 0.
    let rows = pairs.len().max(9);
    let mut a = DMatrix::<f64>::zeros(rows, 9);
    for (i, (&(x1, y1), &(x2, y2))) in na.iter().zip(nb.iter()).enumerate() {
        a[(i, 0)] = x2 * x1;
        a[(i, 1)] = x2 * y1;
        a[(i, 2)] = x2;
        a[(i, 3)] = y2 * x1;
        a[(i, 4)] = y2 * y1;
        a[(i, 5)] = y2;
        a[(i, 6)] = x1;
        a[(i, 7)] = y1;
        a[(i, 8)] = 1.0;
    }

    let svd = a.svd(false, true);
    let vt = svd.v_t?;
    let min_idx = svd
        .singular_values
        .iter()
        .enumerate()
        .min_by(|a, b| a.1.total_cmp(b.1))?
        .0;
    let f_vec = vt.row(min_idx);
    let f_norm = Matrix3::new(
        f_vec[0], f_vec[1], f_vec[2], f_vec[3], f_vec[4], f_vec[5], f_vec[6], f_vec[7], f_vec[8],
    );
    let e_raw = tb.transpose() * f_norm * ta;
    // Project onto Essential manifold: singular values (s, s, 0).
    let esvd = e_raw.svd(true, true);
    let (Some(u), Some(v_t)) = (esvd.u, esvd.v_t) else {
        return None;
    };
    let s = 0.5 * (esvd.singular_values[0] + esvd.singular_values[1]);
    if s < 1e-12 || !s.is_finite() {
        return None;
    }
    let diag = Matrix3::from_diagonal(&Vector3::new(1.0, 1.0, 0.0));
    Some(u * diag * v_t)
}

/// Sampson error in pixels for correspondence `(pa, pb)` under Essential matrix `e`.
fn sampson_error_px(e: &Matrix3<f64>, pa: (f64, f64), pb: (f64, f64), fx: f64) -> f64 {
    let xa = Vector3::new(pa.0, pa.1, 1.0);
    let xb = Vector3::new(pb.0, pb.1, 1.0);
    let exa = e * xa;
    let etxb = e.transpose() * xb;
    let num = xb.dot(&exa);
    let denom = exa.x * exa.x + exa.y * exa.y + etxb.x * etxb.x + etxb.y * etxb.y;
    if denom < 1e-18 {
        return f64::INFINITY;
    }
    libm::fabs(num) / libm::sqrt(denom) * fx
}

/// Triangulate a 3D point from 2+ views using linear DLT.
fn triangulate_dlt(views: &[(CvPose, (f64, f64))]) -> Option<Vector3<f64>> {
    if views.len() < 2 {
        return None;
    }
    let mut a = DMatrix::<f64>::zeros(views.len() * 2, 4);
    for (i, &(pose, (x, y))) in views.iter().enumerate() {
        let p0 = pose.r.row(0);
        let p1 = pose.r.row(1);
        let p2 = pose.r.row(2);
        let r0 = i * 2;
        let r1 = i * 2 + 1;
        a[(r0, 0)] = x * p2[0] - p0[0];
        a[(r0, 1)] = x * p2[1] - p0[1];
        a[(r0, 2)] = x * p2[2] - p0[2];
        a[(r0, 3)] = x * pose.t.z - pose.t.x;

        a[(r1, 0)] = y * p2[0] - p1[0];
        a[(r1, 1)] = y * p2[1] - p1[1];
        a[(r1, 2)] = y * p2[2] - p1[2];
        a[(r1, 3)] = y * pose.t.z - pose.t.y;
    }
    let svd = a.svd(false, true);
    let vt = svd.v_t?;
    let min_idx = svd
        .singular_values
        .iter()
        .enumerate()
        .min_by(|a, b| a.1.total_cmp(b.1))?
        .0;
    let h = vt.row(min_idx);
    if h[3].abs() < 1e-12 || !h[3].is_finite() {
        return None;
    }
    let pt = Vector3::new(h[0] / h[3], h[1] / h[3], h[2] / h[3]);
    if !pt.iter().all(|v| v.is_finite()) {
        return None;
    }
    Some(pt)
}

/// Refines a single 3D point against multiple fixed poses using Gauss-Newton iterations.
fn refine_point_gn(
    initial: Vector3<f64>,
    views: &[(CvPose, (f64, f64))],
    intr: &Intrinsics,
) -> Option<Vector3<f64>> {
    let mut x = initial;
    for _ in 0..8 {
        let mut h = Matrix3::<f64>::zeros();
        let mut g = Vector3::<f64>::zeros();
        for &(pose, (obs_x, obs_y)) in views {
            let pc = pose.r * x + pose.t;
            if pc.z <= 1e-6 {
                return None;
            }
            let inv_z = 1.0 / pc.z;
            let xn = pc.x * inv_z;
            let yn = pc.y * inv_z;
            let rx = xn - obs_x;
            let ry = yn - obs_y;
            let j_proj = nalgebra::Matrix2x3::new(inv_z, 0.0, -xn * inv_z, 0.0, inv_z, -yn * inv_z);
            let j = j_proj * pose.r;
            h += j.transpose() * j;
            g += j.transpose() * nalgebra::Vector2::new(rx, ry);
        }
        // Small damping for numerical stability.
        h += Matrix3::identity() * 1e-9;
        let chol = h.cholesky()?;
        let dx = chol.solve(&(-g));
        if !dx.iter().all(|v| v.is_finite()) {
            break;
        }
        x += dx;
        if dx.norm() * intr.fx < 1e-5 {
            break;
        }
    }
    Some(x)
}

/// Computes parallax angle in degrees between two views observing 3D point `x_w`.
fn parallax_deg(c1: Vector3<f64>, c2: Vector3<f64>, x_w: Vector3<f64>) -> f64 {
    let r1 = x_w - c1;
    let r2 = x_w - c2;
    let n1 = r1.norm();
    let n2 = r2.norm();
    if n1 < 1e-9 || n2 < 1e-9 {
        return 0.0;
    }
    let cos_a = (r1.dot(&r2) / (n1 * n2)).clamp(-1.0, 1.0);
    libm::acos(cos_a) * (180.0 / PI)
}

/// Decompose Essential matrix `e` into the 4 candidate relative poses `(R, t)` with `||t|| = 1`.
fn decompose_essential(e: &Matrix3<f64>) -> Vec<CvPose> {
    let svd = e.svd(true, true);
    let (Some(mut u), Some(mut vt)) = (svd.u, svd.v_t) else {
        return Vec::new();
    };
    if u.determinant() < 0.0 {
        u.set_column(2, &(-u.column(2)));
    }
    if vt.determinant() < 0.0 {
        vt.set_row(2, &(-vt.row(2)));
    }
    let w = Matrix3::new(0.0, -1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0);
    let r1 = project_so3(u * w * vt);
    let r2 = project_so3(u * w.transpose() * vt);
    let t = u.column(2).into_owned().normalize();
    vec![
        CvPose { r: r1, t },
        CvPose { r: r1, t: -t },
        CvPose { r: r2, t },
        CvPose { r: r2, t: -t },
    ]
}

/// Pure-rotation RANSAC check (Kabsch/Procrustes SVD on normalized unit rays).
/// Returns `(inlier_fraction, median_err_px)`.
fn rotation_only_fit(pairs: &[PointPair], fx: f64, rng: &mut SplitMix64) -> (f64, f64) {
    if pairs.len() < 3 {
        return (1.0, 0.0);
    }
    let rays_a: Vec<Vector3<f64>> = pairs
        .iter()
        .map(|&(p, _)| Vector3::new(p.0, p.1, 1.0).normalize())
        .collect();
    let rays_b: Vec<Vector3<f64>> = pairs
        .iter()
        .map(|&(_, p)| Vector3::new(p.0, p.1, 1.0).normalize())
        .collect();

    let mut best_inliers = 0usize;
    let mut best_r = Matrix3::identity();
    for _ in 0..80 {
        let idx = rng.sample_distinct(pairs.len(), 3);
        let mut h = Matrix3::<f64>::zeros();
        for &i in &idx {
            h += rays_b[i] * rays_a[i].transpose();
        }
        let r = project_so3(h);
        let mut inliers = 0usize;
        let inlier_thresh = (1.5_f64).min(0.006 * fx).max(2e-4);
        for (i, ra) in rays_a.iter().enumerate() {
            let pred = r * ra;
            if pred.z <= 1e-6 {
                continue;
            }
            let err = libm::hypot(
                pred.x / pred.z - pairs[i].1.0,
                pred.y / pred.z - pairs[i].1.1,
            ) * fx;
            if err < inlier_thresh {
                inliers += 1;
            }
        }
        if inliers > best_inliers {
            best_inliers = inliers;
            best_r = r;
        }
    }

    let mut errs = Vec::with_capacity(pairs.len());
    for (i, ra) in rays_a.iter().enumerate() {
        let pred = best_r * ra;
        if pred.z <= 1e-6 {
            errs.push(1e6);
        } else {
            errs.push(
                libm::hypot(
                    pred.x / pred.z - pairs[i].1.0,
                    pred.y / pred.z - pairs[i].1.1,
                ) * fx,
            );
        }
    }
    (best_inliers as f64 / pairs.len() as f64, median(errs))
}

/// Checks if a pose estimate from normalized 6-point DLT is valid.
fn pnp_dlt_6pt(corrs: &[(Vector3<f64>, (f64, f64))]) -> Option<CvPose> {
    if corrs.len() < 6 {
        return None;
    }
    // Normalize 3D points.
    let n = corrs.len() as f64;
    let c3 = corrs.iter().map(|c| c.0).sum::<Vector3<f64>>() / n;
    let d3 = corrs.iter().map(|c| (c.0 - c3).norm()).sum::<f64>() / n;
    if d3 < 1e-12 || !d3.is_finite() {
        return None;
    }
    let s3 = libm::sqrt(3.0) / d3;

    // Normalize 2D points.
    let pts2: Vec<(f64, f64)> = corrs.iter().map(|c| c.1).collect();
    let (n2, t2) = normalize_2d(&pts2)?;

    let mut a = DMatrix::<f64>::zeros(corrs.len() * 2, 12);
    for (i, ((x_w, _), &(u, v))) in corrs.iter().zip(n2.iter()).enumerate() {
        let xn = (x_w.x - c3.x) * s3;
        let yn = (x_w.y - c3.y) * s3;
        let zn = (x_w.z - c3.z) * s3;
        let r0 = i * 2;
        let r1 = i * 2 + 1;
        a[(r0, 0)] = xn;
        a[(r0, 1)] = yn;
        a[(r0, 2)] = zn;
        a[(r0, 3)] = 1.0;
        a[(r0, 8)] = -u * xn;
        a[(r0, 9)] = -u * yn;
        a[(r0, 10)] = -u * zn;
        a[(r0, 11)] = -u;

        a[(r1, 4)] = xn;
        a[(r1, 5)] = yn;
        a[(r1, 6)] = zn;
        a[(r1, 7)] = 1.0;
        a[(r1, 8)] = -v * xn;
        a[(r1, 9)] = -v * yn;
        a[(r1, 10)] = -v * zn;
        a[(r1, 11)] = -v;
    }
    let svd = a.svd(false, true);
    let vt = svd.v_t?;
    let min_idx = svd
        .singular_values
        .iter()
        .enumerate()
        .min_by(|a, b| a.1.total_cmp(b.1))?
        .0;
    let pvec = vt.row(min_idx);
    let p_norm = nalgebra::Matrix3x4::new(
        pvec[0], pvec[1], pvec[2], pvec[3], pvec[4], pvec[5], pvec[6], pvec[7], pvec[8], pvec[9],
        pvec[10], pvec[11],
    );
    let t2_inv = t2.try_inverse()?;
    let mut t3 = nalgebra::Matrix4::identity();
    t3[(0, 0)] = s3;
    t3[(1, 1)] = s3;
    t3[(2, 2)] = s3;
    t3[(0, 3)] = -s3 * c3.x;
    t3[(1, 3)] = -s3 * c3.y;
    t3[(2, 3)] = -s3 * c3.z;
    let p = t2_inv * p_norm * t3;
    let mut r_raw = p.fixed_view::<3, 3>(0, 0).into_owned();
    let mut t_raw = p.fixed_view::<3, 1>(0, 3).into_owned();

    // P is defined up to sign: flip BOTH R and t together so det(R) > 0 before SO(3) projection.
    if r_raw.determinant() < 0.0 {
        r_raw = -r_raw;
        t_raw = -t_raw;
    }
    let svdr = r_raw.svd(true, true);
    let scale = (svdr.singular_values[0] + svdr.singular_values[1] + svdr.singular_values[2]) / 3.0;
    if scale < 1e-12 || !scale.is_finite() {
        return None;
    }
    let r = project_so3(r_raw);
    t_raw /= scale;
    let pos_count = corrs
        .iter()
        .filter(|(xw, _)| (r * xw + t_raw).z > 0.0)
        .count();
    if pos_count * 2 < corrs.len() {
        return None;
    }
    Some(CvPose { r, t: t_raw })
}

/// Pose-only Levenberg-Marquardt refinement with optional Huber loss.
fn refine_pose_lm(
    initial: CvPose,
    corrs: &[(Vector3<f64>, (f64, f64))],
    intr: &Intrinsics,
    huber: bool,
) -> CvPose {
    let mut pose = initial;
    let mut lambda = 1e-3;
    let cost_of = |p: &CvPose| -> f64 {
        let mut s = 0.0;
        for &(xw, (ox, oy)) in corrs {
            let Some((px, py, _)) = p.project_norm(xw) else {
                s += 1e6;
                continue;
            };
            let rx = (px - ox) * intr.fx;
            let ry = (py - oy) * intr.fy;
            let e = libm::hypot(rx, ry);
            s += if huber && e > HUBER_DELTA_PX {
                2.0 * HUBER_DELTA_PX * (e - 0.5 * HUBER_DELTA_PX)
            } else {
                e * e
            };
        }
        s
    };
    let mut cur_cost = cost_of(&pose);
    for _ in 0..15 {
        let mut h = Matrix6::<f64>::zeros();
        let mut g = Vector6::<f64>::zeros();
        for &(xw, (ox, oy)) in corrs {
            let pc = pose.r * xw + pose.t;
            if pc.z <= 1e-6 {
                continue;
            }
            let inv_z = 1.0 / pc.z;
            let xn = pc.x * inv_z;
            let yn = pc.y * inv_z;
            let rx = (xn - ox) * intr.fx;
            let ry = (yn - oy) * intr.fy;
            let w = if huber {
                let s = libm::hypot(rx, ry) / HUBER_DELTA_PX;
                1.0 / (1.0 + s * s)
            } else {
                1.0
            };
            // d(p_cam) / d(delta_w, delta_t) = [-[pc]_x, I]
            let j_x = [
                intr.fx * (-xn * yn),
                intr.fx * (1.0 + xn * xn),
                intr.fx * (-yn),
                intr.fx * inv_z,
                0.0,
                intr.fx * (-xn * inv_z),
            ];
            let j_y = [
                intr.fy * (-(1.0 + yn * yn)),
                intr.fy * (xn * yn),
                intr.fy * xn,
                0.0,
                intr.fy * inv_z,
                intr.fy * (-yn * inv_z),
            ];
            for r in 0..6 {
                g[r] += w * (j_x[r] * rx + j_y[r] * ry);
                for c in 0..6 {
                    h[(r, c)] += w * (j_x[r] * j_x[c] + j_y[r] * j_y[c]);
                }
            }
        }
        let mut h_d = h;
        for i in 0..6 {
            h_d[(i, i)] += lambda * h[(i, i)].max(1.0);
        }
        let Some(chol) = h_d.cholesky() else {
            lambda *= 10.0;
            continue;
        };
        let step = chol.solve(&(-g));
        if !step.iter().all(|v| v.is_finite()) {
            break;
        }
        let dw = Vector3::new(step[0], step[1], step[2]);
        let dt = Vector3::new(step[3], step[4], step[5]);
        let cand = pose.compose(dw, dt);
        let new_cost = cost_of(&cand);
        if new_cost < cur_cost {
            let improvement = cur_cost - new_cost;
            pose = cand;
            cur_cost = new_cost;
            lambda = (lambda * 0.3).max(1e-9);
            if improvement < 1e-8 || step.norm() < 1e-7 {
                break;
            }
        } else {
            lambda = (lambda * 5.0).min(1e9);
        }
    }
    pose
}

/// Deterministic RANSAC PnP using normalized 6-point DLT + nearest-pose warm-start + LM polish.
fn solve_pnp_ransac(
    corrs: &[(Vector3<f64>, (f64, f64))],
    intr: &Intrinsics,
    warm_start: Option<CvPose>,
    rng: &mut SplitMix64,
) -> Option<(CvPose, usize)> {
    if corrs.len() < 6 {
        return None;
    }
    let mut best_inliers = Vec::new();
    let mut best_pose = None;
    let iters = if corrs.len() <= 12 { 150 } else { 250 };
    // Looser initial threshold because 6-point DLT projected to SO(3) can carry 1-2 deg noise.
    let init_thresh_px = 12.0;

    let count_inliers = |p: &CvPose, thresh: f64| -> Vec<usize> {
        let mut inl = Vec::with_capacity(corrs.len());
        for (i, &(xw, (ox, oy))) in corrs.iter().enumerate() {
            if let Some((px, py, _)) = p.project_norm(xw) {
                if libm::hypot((px - ox) * intr.fx, (py - oy) * intr.fy) < thresh {
                    inl.push(i);
                }
            }
        }
        inl
    };

    if let Some(ws) = warm_start {
        let refined = refine_pose_lm(ws, corrs, intr, true);
        let inl = count_inliers(&refined, 4.0);
        if inl.len() > best_inliers.len() {
            best_inliers = inl;
            best_pose = Some(refined);
        }
    }

    // If warm start didn't already capture a strong majority of correspondences, run 6-pt DLT RANSAC.
    if best_inliers.len() * 10 < corrs.len() * 7 {
        for _ in 0..iters {
            let idxs = rng.sample_distinct(corrs.len(), 6);
            let subset: Vec<_> = idxs.iter().map(|&i| corrs[i]).collect();
            let Some(cand) = pnp_dlt_6pt(&subset) else {
                continue;
            };
            let inliers = count_inliers(&cand, init_thresh_px);
            if inliers.len() > best_inliers.len() {
                best_inliers = inliers;
                best_pose = Some(cand);
            }
        }
    }

    let mut pose = best_pose?;
    if best_inliers.len() >= 6 {
        let inlier_corrs: Vec<_> = best_inliers.iter().map(|&i| corrs[i]).collect();
        pose = refine_pose_lm(pose, &inlier_corrs, intr, true);
        // Re-collect inliers against ALL correspondences with tight threshold after Huber polish.
        let refined_inliers: Vec<_> = corrs
            .iter()
            .copied()
            .filter(|&(xw, (ox, oy))| {
                pose.project_norm(xw).is_some_and(|(px, py, _)| {
                    libm::hypot((px - ox) * intr.fx, (py - oy) * intr.fy) < 3.5
                })
            })
            .collect();
        if refined_inliers.len() >= 6 {
            pose = refine_pose_lm(pose, &refined_inliers, intr, false);
            return Some((pose, refined_inliers.len()));
        }
    }
    Some((pose, best_inliers.len()))
}

/// Global Levenberg-Marquardt Bundle Adjustment with exact Schur complement eliminating 3D points.
fn bundle_adjust(
    poses: &mut [CvPose],
    points: &mut [Vector3<f64>],
    obs: &[(usize, usize, f64, f64)], // (cam_idx, pt_idx, undist_x, undist_y)
    intr: &Intrinsics,
    huber: bool,
    max_iters: usize,
) {
    let n_cam = poses.len();
    let n_pt = points.len();
    if n_cam < 2 || n_pt == 0 || obs.is_empty() {
        return;
    }

    let cost_fn = |ps: &[CvPose], pts: &[Vector3<f64>]| -> f64 {
        let mut s = 0.0;
        for &(ci, pi, ox, oy) in obs {
            let Some((px, py, _)) = ps[ci].project_norm(pts[pi]) else {
                s += 1e6;
                continue;
            };
            let rx = (px - ox) * intr.fx;
            let ry = (py - oy) * intr.fy;
            let e = libm::hypot(rx, ry);
            s += if huber {
                let ratio = e / HUBER_DELTA_PX;
                (HUBER_DELTA_PX * HUBER_DELTA_PX) * libm::log(1.0 + ratio * ratio)
            } else {
                e * e
            };
        }
        s
    };

    let c_dim = n_cam * 6;
    let mut lambda = 1e-3;
    let mut cur_cost = cost_fn(poses, points);

    for _ in 0..max_iters {
        let mut h_cc = DMatrix::<f64>::zeros(c_dim, c_dim);
        let mut g_c = nalgebra::DVector::<f64>::zeros(c_dim);
        let mut h_pp = vec![Matrix3::<f64>::zeros(); n_pt];
        let mut g_p = vec![Vector3::<f64>::zeros(); n_pt];
        // For each obs, store (cam_idx, 6x3 block W_cp = Jc^T * w * Jp).
        let mut w_cp_per_pt: Vec<Vec<(usize, nalgebra::Matrix6x3<f64>)>> = vec![Vec::new(); n_pt];

        for &(ci, pi, ox, oy) in obs {
            let pc = poses[ci].r * points[pi] + poses[ci].t;
            if pc.z <= 1e-6 {
                continue;
            }
            let inv_z = 1.0 / pc.z;
            let xn = pc.x * inv_z;
            let yn = pc.y * inv_z;
            let rx = (xn - ox) * intr.fx;
            let ry = (yn - oy) * intr.fy;
            let w = if huber {
                let s = libm::hypot(rx, ry) / HUBER_DELTA_PX;
                1.0 / (1.0 + s * s)
            } else {
                1.0
            };

            let jc = nalgebra::Matrix2x6::from_rows(&[
                nalgebra::RowVector6::new(
                    intr.fx * (-xn * yn),
                    intr.fx * (1.0 + xn * xn),
                    intr.fx * (-yn),
                    intr.fx * inv_z,
                    0.0,
                    intr.fx * (-xn * inv_z),
                ),
                nalgebra::RowVector6::new(
                    intr.fy * (-(1.0 + yn * yn)),
                    intr.fy * (xn * yn),
                    intr.fy * xn,
                    0.0,
                    intr.fy * inv_z,
                    intr.fy * (-yn * inv_z),
                ),
            ]);
            let j_proj = nalgebra::Matrix2x3::new(
                intr.fx * inv_z,
                0.0,
                -intr.fx * xn * inv_z,
                0.0,
                intr.fy * inv_z,
                -intr.fy * yn * inv_z,
            );
            let jp = j_proj * poses[ci].r;
            let r_vec = nalgebra::Vector2::new(rx, ry);

            // Camera block.
            let c_off = ci * 6;
            let hci = jc.transpose() * jc * w;
            let gci = jc.transpose() * r_vec * w;
            for r in 0..6 {
                g_c[c_off + r] += gci[r];
                for c in 0..6 {
                    h_cc[(c_off + r, c_off + c)] += hci[(r, c)];
                }
            }
            // Point block.
            h_pp[pi] += jp.transpose() * jp * w;
            g_p[pi] += jp.transpose() * r_vec * w;
            // Cross block.
            let wcp = jc.transpose() * jp * w;
            w_cp_per_pt[pi].push((ci, wcp));
        }

        // LM damping on camera diagonal + strong gauge prior on camera 0 (fix frame 0 + overall scale).
        for i in 0..c_dim {
            let d = h_cc[(i, i)].max(1.0);
            h_cc[(i, i)] += lambda * d;
        }
        // Fix camera 0 rotation & translation strongly, and fix camera 1 translation norm via small prior on first non-zero axis.
        for i in 0..6 {
            h_cc[(i, i)] += 1e9;
        }
        let mut h_pp_inv = vec![Matrix3::<f64>::zeros(); n_pt];
        let mut valid_pt = vec![false; n_pt];
        for pi in 0..n_pt {
            let mut m = h_pp[pi];
            for k in 0..3 {
                m[(k, k)] += lambda * m[(k, k)].max(1.0);
            }
            if let Some(inv) = m.try_inverse() {
                h_pp_inv[pi] = inv;
                valid_pt[pi] = true;
            }
        }

        // Build Schur complement using upper-triangle symmetry + nalgebra fixed_view_mut (opt-level 3!).
        let mut s_mat = h_cc;
        let mut rhs = -g_c;
        for pi in 0..n_pt {
            if !valid_pt[pi] {
                continue;
            }
            let inv = h_pp_inv[pi];
            let inv_gp = inv * g_p[pi];
            let list = &w_cp_per_pt[pi];
            let wi_invs: Vec<nalgebra::Matrix6x3<f64>> =
                list.iter().map(|(_, w_i)| w_i * inv).collect();
            for (idx_i, &(ci, ref w_i)) in list.iter().enumerate() {
                let c_i = ci * 6;
                let contrib = w_i * inv_gp;
                for r in 0..6 {
                    rhs[c_i + r] += contrib[r];
                }
                let wi_inv = &wi_invs[idx_i];
                for &(cj, ref w_j) in &list[idx_i..] {
                    let c_j = cj * 6;
                    let block = wi_inv * w_j.transpose();
                    let mut v = s_mat.fixed_view_mut::<6, 6>(c_i, c_j);
                    v -= block;
                    if ci != cj {
                        let mut vt = s_mat.fixed_view_mut::<6, 6>(c_j, c_i);
                        vt -= block.transpose();
                    }
                }
            }
        }

        let Some(chol) = s_mat.cholesky() else {
            lambda = (lambda * 10.0).min(1e9);
            continue;
        };
        let d_cam = chol.solve(&rhs);
        if !d_cam.iter().all(|v| v.is_finite()) {
            lambda = (lambda * 10.0).min(1e9);
            continue;
        }

        let mut cand_poses = poses.to_vec();
        for (ci, p) in cand_poses.iter_mut().enumerate().skip(1) {
            let o = ci * 6;
            let dw = Vector3::new(d_cam[o], d_cam[o + 1], d_cam[o + 2]);
            let dt = Vector3::new(d_cam[o + 3], d_cam[o + 4], d_cam[o + 5]);
            *p = p.compose(dw, dt);
        }

        let mut cand_pts = points.to_vec();
        for pi in 0..n_pt {
            if !valid_pt[pi] {
                continue;
            }
            let mut sum_w_dc = Vector3::<f64>::zeros();
            for &(ci, ref w_i) in &w_cp_per_pt[pi] {
                let o = ci * 6;
                let dc = Vector6::new(
                    d_cam[o],
                    d_cam[o + 1],
                    d_cam[o + 2],
                    d_cam[o + 3],
                    d_cam[o + 4],
                    d_cam[o + 5],
                );
                sum_w_dc += w_i.transpose() * dc;
            }
            let d_pt = -h_pp_inv[pi] * (g_p[pi] + sum_w_dc);
            if d_pt.iter().all(|v| v.is_finite()) {
                cand_pts[pi] += d_pt;
            }
        }

        let new_cost = cost_fn(&cand_poses, &cand_pts);
        if new_cost < cur_cost {
            let diff = cur_cost - new_cost;
            poses.copy_from_slice(&cand_poses);
            points.copy_from_slice(&cand_pts);
            cur_cost = new_cost;
            lambda = (lambda * 0.3).max(1e-9);
            if diff < 1e-6 * cur_cost.max(1.0) && d_cam.norm() < 1e-5 {
                break;
            }
        } else {
            lambda = (lambda * 5.0).min(1e9);
            if lambda >= 1e9 {
                break;
            }
        }
    }
}

/// Solves camera poses and 3D points deterministically from 2D tracks.
pub fn solve_camera(
    tracks: &BTreeMap<String, Track2D>,
    width: u32,
    height: u32,
    focal_length_mm: f64,
    sensor_width_mm: f64,
    k1: f64,
    seed: u64,
) -> Result<CameraSolution> {
    if !focal_length_mm.is_finite() || focal_length_mm <= 0.0 {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            "/focal_length_mm",
            "focal_length_mm must be finite and > 0.0",
        ));
    }
    if !sensor_width_mm.is_finite() || sensor_width_mm <= 0.0 {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            "/sensor_width_mm",
            "sensor_width_mm must be finite and > 0.0",
        ));
    }
    if !k1.is_finite() {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            "/k1",
            "k1 must be finite",
        ));
    }

    let fx = (focal_length_mm / sensor_width_mm) * f64::from(width);
    let fy = fx;
    let cx = f64::from(width) * 0.5;
    let cy = f64::from(height) * 0.5;
    let intr = Intrinsics { fx, fy, cx, cy, k1 };

    // Collect valid tracks (>= 2 finite observations) in deterministic BTreeMap order.
    let mut valid_tracks: Vec<ValidTrack> = Vec::new();
    let mut frame_counts: BTreeMap<u64, usize> = BTreeMap::new();
    for (id, track) in tracks {
        let mut obs_map = BTreeMap::new();
        for o in &track.observations {
            if o.x.is_finite() && o.y.is_finite() {
                obs_map.insert(o.frame, intr.undistort(o.x, o.y));
            }
        }
        if obs_map.len() >= 2 {
            for &f in obs_map.keys() {
                *frame_counts.entry(f).or_insert(0) += 1;
            }
            valid_tracks.push((id.clone(), obs_map));
        }
    }

    if valid_tracks.len() < MIN_SOLVE_TRACKS {
        return Err(Error::new(
            Code::TrackingNotEnoughTracks,
            "/clip",
            format!(
                "only {} valid tracks (>= 2 frames); need at least {MIN_SOLVE_TRACKS}",
                valid_tracks.len()
            ),
        )
        .hint("detect and track more static feature points across at least 2 frames"));
    }

    // Collect frames having >= 8 track observations.
    let candidate_frames: Vec<u64> = frame_counts
        .iter()
        .filter(|&(_, &c)| c >= MIN_SOLVE_TRACKS)
        .map(|(&f, _)| f)
        .collect();
    if candidate_frames.len() < 2 {
        return Err(Error::new(
            Code::TrackingDegenerateMotion,
            "/clip",
            "fewer than 2 frames have at least 8 shared tracks",
        ));
    }

    // Stationary camera check: maximum pixel displacement across all tracks.
    let mut max_disp_px = 0.0f64;
    for (_, obs_map) in &valid_tracks {
        if let Some((_, first)) = obs_map.iter().next() {
            for &(x, y) in obs_map.values() {
                let d = libm::hypot(x - first.0, y - first.1) * fx;
                if d > max_disp_px {
                    max_disp_px = d;
                }
            }
        }
    }
    if max_disp_px < 0.25 {
        return Err(Error::new(
            Code::TrackingDegenerateMotion,
            "/clip",
            format!("camera appears stationary (max feature displacement {max_disp_px:.4} px)"),
        )
        .hint("use footage with camera translation parallax"));
    }

    // Generate deterministic candidate two-view pairs.
    let first_f = candidate_frames[0];
    let n_cf = candidate_frames.len();
    let mut pair_list: Vec<(u64, u64)> = Vec::new();
    let mut seen_pairs: BTreeSet<(u64, u64)> = BTreeSet::new();
    let step = (n_cf / 8).max(1);
    for idx in (1..n_cf).step_by(step) {
        let p = (first_f, candidate_frames[idx]);
        if seen_pairs.insert(p) {
            pair_list.push(p);
        }
    }
    let last_f = candidate_frames[n_cf - 1];
    if seen_pairs.insert((first_f, last_f)) {
        pair_list.push((first_f, last_f));
    }
    // Also add mid-span pair.
    if n_cf >= 4 {
        let mid_a = candidate_frames[n_cf / 4];
        let mid_b = candidate_frames[(3 * n_cf) / 4];
        if seen_pairs.insert((mid_a, mid_b)) {
            pair_list.push((mid_a, mid_b));
        }
    }

    let mut rng = SplitMix64::new(seed);
    let mut best_init: Option<(u64, u64, CvPose, f64, usize)> = None;

    for (fa, fb) in pair_list {
        let mut corrs: Vec<IndexedPair> = Vec::new();
        for (ti, (_, obs)) in valid_tracks.iter().enumerate() {
            if let (Some(&pa), Some(&pb)) = (obs.get(&fa), obs.get(&fb)) {
                corrs.push((ti, pa, pb));
            }
        }
        if corrs.len() < MIN_SOLVE_TRACKS {
            continue;
        }
        let pairs: Vec<PointPair> = corrs.iter().map(|c| (c.1, c.2)).collect();

        // Check pure rotation first: require BOTH tiny pixel error AND tiny angular error
        // (scaled by fx) so tiny test images (e.g. 8x8) are not falsely flagged as pure rotation.
        let rot_px_thresh = (0.75_f64).min(0.003 * fx).max(1e-4);
        let (rot_inlier_frac, rot_med_err) = rotation_only_fit(&pairs, fx, &mut rng);
        if rot_inlier_frac >= 0.85 && rot_med_err < rot_px_thresh {
            continue;
        }

        // RANSAC Hartley-normalized 8-point Essential matrix.
        let mut best_e: Option<Matrix3<f64>> = None;
        let mut best_inliers: Vec<usize> = Vec::new();
        let ransac_iters = 400usize;
        for _ in 0..ransac_iters {
            let idxs = rng.sample_distinct(pairs.len(), 8);
            let sample: Vec<_> = idxs.iter().map(|&i| pairs[i]).collect();
            let Some(e) = estimate_essential_8pt(&sample) else {
                continue;
            };
            let mut inliers = Vec::with_capacity(pairs.len());
            for (i, &(pa, pb)) in pairs.iter().enumerate() {
                if sampson_error_px(&e, pa, pb, fx) < 2.0 {
                    inliers.push(i);
                }
            }
            if inliers.len() > best_inliers.len() {
                best_inliers = inliers;
                best_e = Some(e);
            }
        }

        let Some(mut e_mat) = best_e else {
            continue;
        };
        if best_inliers.len() < MIN_SOLVE_TRACKS {
            continue;
        }
        // Re-estimate E on all inliers twice (iterative LO-RANSAC refit).
        let inlier_pairs: Vec<_> = best_inliers.iter().map(|&i| pairs[i]).collect();
        if let Some(e_ref) = estimate_essential_8pt(&inlier_pairs) {
            e_mat = e_ref;
            let refit_inliers: Vec<usize> = pairs
                .iter()
                .enumerate()
                .filter(|&(_, &(pa, pb))| sampson_error_px(&e_mat, pa, pb, fx) < 2.5)
                .map(|(i, _)| i)
                .collect();
            if refit_inliers.len() >= best_inliers.len() {
                best_inliers = refit_inliers;
                let refit_pairs: Vec<_> = best_inliers.iter().map(|&i| pairs[i]).collect();
                if let Some(e_ref2) = estimate_essential_8pt(&refit_pairs) {
                    e_mat = e_ref2;
                }
            }
        }

        // 4-pose chirality check.
        let pose_a = CvPose::identity();
        let mut best_pose_b: Option<(CvPose, usize, f64)> = None;
        for cand_b in decompose_essential(&e_mat) {
            let mut good = 0usize;
            let mut angles = Vec::with_capacity(best_inliers.len());
            let ca = pose_a.center();
            let cb = cand_b.center();
            for &idx in &best_inliers {
                let (_, pa, pb) = corrs[idx];
                if let Some(xw) = triangulate_dlt(&[(pose_a, pa), (cand_b, pb)]) {
                    if let (Some((xa, ya, _)), Some((xb, yb, _))) =
                        (pose_a.project_norm(xw), cand_b.project_norm(xw))
                    {
                        let ea = libm::hypot((xa - pa.0) * fx, (ya - pa.1) * fy);
                        let eb = libm::hypot((xb - pb.0) * fx, (yb - pb.1) * fy);
                        if ea < 6.0 && eb < 6.0 {
                            good += 1;
                            angles.push(parallax_deg(ca, cb, xw));
                        }
                    }
                }
            }
            if good >= MIN_SOLVE_TRACKS {
                let med_ang = median(angles);
                if best_pose_b.as_ref().is_none_or(|b| good > b.1) {
                    best_pose_b = Some((cand_b, good, med_ang));
                }
            }
        }

        if let Some((pose_b, good, med_ang)) = best_pose_b {
            if med_ang < MIN_PARALLAX_DEG {
                continue;
            }
            let score = (good as f64) * med_ang.min(15.0);
            if best_init
                .as_ref()
                .is_none_or(|b| score > (b.4 as f64) * b.3.min(15.0))
            {
                best_init = Some((fa, fb, pose_b, med_ang, good));
            }
        }
    }

    let Some((init_a, init_b, pose_b, _, _)) = best_init else {
        return Err(Error::new(
            Code::TrackingDegenerateMotion,
            "/clip",
            "insufficient translation parallax (stationary or pure rotation)",
        )
        .hint("ensure the camera translates with at least 0.5 degrees of parallax"));
    };

    // Initialize reconstruction.
    let mut solved_poses: BTreeMap<u64, CvPose> = BTreeMap::new();
    solved_poses.insert(init_a, CvPose::identity());
    solved_poses.insert(init_b, pose_b);

    let mut points_3d: BTreeMap<usize, Vector3<f64>> = BTreeMap::new();
    let triangulate_new = |poses: &BTreeMap<u64, CvPose>,
                           pts: &mut BTreeMap<usize, Vector3<f64>>| {
        for (ti, (_, obs)) in valid_tracks.iter().enumerate() {
            if pts.contains_key(&ti) {
                continue;
            }
            let views: Vec<(CvPose, (f64, f64))> = obs
                .iter()
                .filter_map(|(&f, &p)| poses.get(&f).map(|&pose| (pose, p)))
                .collect();
            if views.len() < 2 {
                continue;
            }
            let Some(mut xw) = triangulate_dlt(&views) else {
                continue;
            };
            if let Some(ref_x) = refine_point_gn(xw, &views, &intr) {
                xw = ref_x;
            }
            // Verify positive depth and reasonable initial reprojection error.
            let ok = views.iter().all(|&(pose, (ox, oy))| {
                pose.project_norm(xw)
                    .is_some_and(|(px, py, _)| libm::hypot((px - ox) * fx, (py - oy) * fy) < 8.0)
            });
            if ok {
                pts.insert(ti, xw);
            }
        }
    };
    triangulate_new(&solved_poses, &mut points_3d);

    // Quick 2-view BA polish to eliminate initialization noise before incremental PnP.
    if points_3d.len() >= MIN_SOLVE_TRACKS {
        let mut two_poses = vec![solved_poses[&init_a], solved_poses[&init_b]];
        let two_tis: Vec<usize> = points_3d.keys().copied().collect();
        let mut two_pts: Vec<Vector3<f64>> = two_tis.iter().map(|ti| points_3d[ti]).collect();
        let mut two_obs = Vec::with_capacity(two_tis.len() * 2);
        for (pi, &ti) in two_tis.iter().enumerate() {
            if let Some(&(ox, oy)) = valid_tracks[ti].1.get(&init_a) {
                two_obs.push((0usize, pi, ox, oy));
            }
            if let Some(&(ox, oy)) = valid_tracks[ti].1.get(&init_b) {
                two_obs.push((1usize, pi, ox, oy));
            }
        }
        bundle_adjust(&mut two_poses, &mut two_pts, &two_obs, &intr, true, 15);
        solved_poses.insert(init_b, two_poses[1]);
        for (pi, &ti) in two_tis.iter().enumerate() {
            points_3d.insert(ti, two_pts[pi]);
        }
    }

    // Incrementally register remaining frames using RANSAC PnP.
    let mut remaining: BTreeSet<u64> = candidate_frames.iter().copied().collect();
    remaining.remove(&init_a);
    remaining.remove(&init_b);
    let mut added_since_ba = 0usize;

    while !remaining.is_empty() {
        // Choose unsolved frame seeing the most reconstructed 3D points (tie-break smallest frame).
        let mut best_next: Option<(u64, usize)> = None;
        for &f in &remaining {
            let cnt = points_3d
                .keys()
                .filter(|&&ti| valid_tracks[ti].1.contains_key(&f))
                .count();
            if cnt >= 6 && best_next.as_ref().is_none_or(|b| cnt > b.1) {
                best_next = Some((f, cnt));
            }
        }
        let Some((next_f, _)) = best_next else {
            break;
        };
        remaining.remove(&next_f);
        let corrs: Vec<(Vector3<f64>, (f64, f64))> = points_3d
            .iter()
            .filter_map(|(&ti, &xw)| valid_tracks[ti].1.get(&next_f).map(|&p| (xw, p)))
            .collect();
        // Warm-start from nearest already-solved frame for smooth video trajectories.
        let warm_start = solved_poses
            .iter()
            .min_by_key(|&(&sf, _)| sf.abs_diff(next_f))
            .map(|(_, &p)| p);
        if let Some((pose, inliers)) = solve_pnp_ransac(&corrs, &intr, warm_start, &mut rng) {
            if inliers >= 6 {
                solved_poses.insert(next_f, pose);
                triangulate_new(&solved_poses, &mut points_3d);
                added_since_ba += 1;
                if added_since_ba >= 15 && points_3d.len() >= MIN_SOLVE_TRACKS {
                    added_since_ba = 0;
                    let f_ord: Vec<u64> = solved_poses.keys().copied().collect();
                    let f_to_c: BTreeMap<u64, usize> =
                        f_ord.iter().enumerate().map(|(i, &f)| (f, i)).collect();
                    let p_ord: Vec<usize> = points_3d.keys().copied().collect();
                    let mut p_vec: Vec<CvPose> = f_ord.iter().map(|f| solved_poses[f]).collect();
                    let mut x_vec: Vec<Vector3<f64>> = p_ord.iter().map(|t| points_3d[t]).collect();
                    let mut o_vec = Vec::new();
                    for (pi, &ti) in p_ord.iter().enumerate() {
                        for (&f, &(ox, oy)) in &valid_tracks[ti].1 {
                            if let Some(&ci) = f_to_c.get(&f) {
                                o_vec.push((ci, pi, ox, oy));
                            }
                        }
                    }
                    bundle_adjust(&mut p_vec, &mut x_vec, &o_vec, &intr, true, 6);
                    for (ci, &f) in f_ord.iter().enumerate() {
                        solved_poses.insert(f, p_vec[ci]);
                    }
                    for (pi, &ti) in p_ord.iter().enumerate() {
                        points_3d.insert(ti, x_vec[pi]);
                    }
                }
            }
        }
    }

    // Re-triangulate ANY valid track with >= 2 solved views (even outliers, so we can classify them cleanly).
    let mut all_points: BTreeMap<usize, Vector3<f64>> = points_3d;
    for (ti, (_, obs)) in valid_tracks.iter().enumerate() {
        if all_points.contains_key(&ti) {
            continue;
        }
        let views: Vec<(CvPose, (f64, f64))> = obs
            .iter()
            .filter_map(|(&f, &p)| solved_poses.get(&f).map(|&pose| (pose, p)))
            .collect();
        if views.len() >= 2 {
            if let Some(xw) = triangulate_dlt(&views) {
                all_points.insert(ti, xw);
            }
        }
    }

    // Pack into contiguous arrays for global BA.
    let frame_order: Vec<u64> = solved_poses.keys().copied().collect();
    let frame_to_ci: BTreeMap<u64, usize> = frame_order
        .iter()
        .enumerate()
        .map(|(i, &f)| (f, i))
        .collect();
    let pt_order: Vec<usize> = all_points.keys().copied().collect();
    let ti_to_pi: BTreeMap<usize, usize> = pt_order
        .iter()
        .enumerate()
        .map(|(i, &ti)| (ti, i))
        .collect();

    let mut poses_vec: Vec<CvPose> = frame_order.iter().map(|f| solved_poses[f]).collect();
    let mut pts_vec: Vec<Vector3<f64>> = pt_order.iter().map(|ti| all_points[ti]).collect();

    let build_obs = |active_pts: &BTreeSet<usize>| -> Vec<(usize, usize, f64, f64)> {
        let mut out = Vec::new();
        for (pi, &ti) in pt_order.iter().enumerate() {
            if !active_pts.contains(&pi) {
                continue;
            }
            for (&f, &(ox, oy)) in &valid_tracks[ti].1 {
                if let Some(&ci) = frame_to_ci.get(&f) {
                    out.push((ci, pi, ox, oy));
                }
            }
        }
        out
    };

    // Pass 1: robust Huber Bundle Adjustment across well-conditioned points (initial mean err < 8 px).
    let mut active_pts: BTreeSet<usize> = BTreeSet::new();
    for (pi, &ti) in pt_order.iter().enumerate() {
        let mut errs = Vec::new();
        for (&f, &(ox, oy)) in &valid_tracks[ti].1 {
            if let Some(&ci) = frame_to_ci.get(&f) {
                let err = poses_vec[ci]
                    .project_norm(pts_vec[pi])
                    .map_or(1e6, |(px, py, _)| {
                        libm::hypot((px - ox) * fx, (py - oy) * fy)
                    });
                errs.push(err);
            }
        }
        if median(errs) < 10.0 {
            active_pts.insert(pi);
        }
    }
    let obs_robust = build_obs(&active_pts);
    bundle_adjust(&mut poses_vec, &mut pts_vec, &obs_robust, &intr, true, 20);

    // Refine every 3D point against the BA camera poses.
    for (pi, &ti) in pt_order.iter().enumerate() {
        let views: Vec<(CvPose, (f64, f64))> = valid_tracks[ti]
            .1
            .iter()
            .filter_map(|(&f, &p)| frame_to_ci.get(&f).map(|&ci| (poses_vec[ci], p)))
            .collect();
        if let Some(xw) = triangulate_dlt(&views) {
            let start = if active_pts.contains(&pi) {
                pts_vec[pi]
            } else {
                xw
            };
            if let Some(ref_x) = refine_point_gn(start, &views, &intr) {
                pts_vec[pi] = ref_x;
            } else {
                pts_vec[pi] = xw;
            }
        }
    }

    // Compute per-track median error for robust outlier classification.
    let mut track_med_err = vec![1e6f64; pt_order.len()];
    for (pi, &ti) in pt_order.iter().enumerate() {
        let mut errs = Vec::new();
        for (&f, &(ox, oy)) in &valid_tracks[ti].1 {
            if let Some(&ci) = frame_to_ci.get(&f) {
                let err = poses_vec[ci]
                    .project_norm(pts_vec[pi])
                    .map_or(1e6, |(px, py, _)| {
                        libm::hypot((px - ox) * fx, (py - oy) * fy)
                    });
                errs.push(err);
            }
        }
        track_med_err[pi] = median(errs);
    }
    let finite_meds: Vec<f64> = track_med_err.iter().copied().filter(|&e| e < 1e3).collect();
    let global_med = median(finite_meds.clone());
    let mad = median(
        finite_meds
            .iter()
            .map(|&e| (e - global_med).abs())
            .collect(),
    );
    let outlier_thresh = (global_med + 4.0 * 1.4826 * mad).clamp(2.5, 6.0);

    let mut inlier_pts: BTreeSet<usize> = BTreeSet::new();
    for (pi, &me) in track_med_err.iter().enumerate() {
        if me <= outlier_thresh {
            inlier_pts.insert(pi);
        }
    }

    // Pass 2: pure L2 Bundle Adjustment polish on inliers only.
    if inlier_pts.len() >= MIN_SOLVE_TRACKS {
        let obs_inliers = build_obs(&inlier_pts);
        bundle_adjust(&mut poses_vec, &mut pts_vec, &obs_inliers, &intr, false, 25);
    } else {
        inlier_pts = active_pts;
    }

    // Canonical gauge transform: frame 0 at origin with identity rotation, unit baseline between frame 0 and last frame.
    let p0 = poses_vec[0];
    let c0 = p0.center();
    let r0_t = p0.r; // transforms world vec into cam-0 cv frame (so cam-0 becomes identity).
    let span_dist = {
        let max_d = poses_vec
            .iter()
            .map(|p| (p.center() - c0).norm())
            .fold(0.0f64, f64::max);
        if max_d > 1e-12 { max_d } else { 1.0 }
    };
    let inv_scale = 1.0 / span_dist;

    // Proper rotation S = diag(1, -1, -1) converts CV camera axes (+X right, +Y down, +Z forward)
    // to Formora camera axes (+X right, +Y up, -Z forward). det(S) = +1.
    let s_cv_to_formora = Matrix3::from_diagonal(&Vector3::new(1.0, -1.0, -1.0));

    let norm_pos = |xw: Vector3<f64>| -> Vector3<f64> { (r0_t * (xw - c0)) * inv_scale };
    let norm_r_cw = |r_w_to_cv: Matrix3<f64>| -> Matrix3<f64> {
        let r_cv_to_w = (r_w_to_cv * r0_t.transpose()).transpose();
        project_so3(r_cv_to_w * s_cv_to_formora)
    };

    // Re-evaluate final reprojection errors on inliers.
    let mut frame_err_sum = vec![0.0f64; frame_order.len()];
    let mut frame_err_cnt = vec![0usize; frame_order.len()];
    let mut total_err_sum = 0.0f64;
    let mut total_err_cnt = 0usize;
    let mut max_err_px = 0.0f64;

    let mut solved_points: BTreeMap<String, SolvedPoint3D> = BTreeMap::new();
    let mut inlier_tracks = 0usize;
    let mut outlier_tracks = 0usize;

    for (ti, (tid, obs)) in valid_tracks.iter().enumerate() {
        let Some(&pi) = ti_to_pi.get(&ti) else {
            outlier_tracks += 1;
            continue;
        };
        let is_inlier = inlier_pts.contains(&pi);
        let mut pt_err_sum = 0.0f64;
        let mut pt_err_cnt = 0usize;
        for (&f, &(ox, oy)) in obs {
            if let Some(&ci) = frame_to_ci.get(&f) {
                let err = poses_vec[ci]
                    .project_norm(pts_vec[pi])
                    .map_or(1e6, |(px, py, _)| {
                        libm::hypot((px - ox) * fx, (py - oy) * fy)
                    });
                pt_err_sum += err;
                pt_err_cnt += 1;
                if is_inlier {
                    frame_err_sum[ci] += err;
                    frame_err_cnt[ci] += 1;
                    total_err_sum += err;
                    total_err_cnt += 1;
                    if err > max_err_px {
                        max_err_px = err;
                    }
                }
            }
        }
        let mean_pt_err = if pt_err_cnt > 0 {
            pt_err_sum / pt_err_cnt as f64
        } else {
            0.0
        };
        let np = norm_pos(pts_vec[pi]);
        if is_inlier {
            inlier_tracks += 1;
        } else {
            outlier_tracks += 1;
        }
        solved_points.insert(
            tid.clone(),
            SolvedPoint3D {
                position: [canon_f64(np.x), canon_f64(np.y), canon_f64(np.z)],
                inlier: is_inlier,
                reprojection_error_px: canon_f64(mean_pt_err),
            },
        );
    }

    let mut solved_frames = Vec::with_capacity(frame_order.len());
    for (ci, &f) in frame_order.iter().enumerate() {
        let p = norm_pos(poses_vec[ci].center());
        let q = mat3_to_quat(norm_r_cw(poses_vec[ci].r));
        let fe = if frame_err_cnt[ci] > 0 {
            frame_err_sum[ci] / frame_err_cnt[ci] as f64
        } else {
            0.0
        };
        solved_frames.push(SolvedCameraFrame {
            frame: f,
            position: [canon_f64(p.x), canon_f64(p.y), canon_f64(p.z)],
            rotation: q,
            reprojection_error_px: canon_f64(fe),
        });
    }

    let mean_reprojection_error_px = if total_err_cnt > 0 {
        canon_f64(total_err_sum / total_err_cnt as f64)
    } else {
        0.0
    };

    Ok(CameraSolution {
        focal_length_mm: canon_f64(focal_length_mm),
        sensor_width_mm: canon_f64(sensor_width_mm),
        fx: canon_f64(fx),
        fy: canon_f64(fy),
        cx: canon_f64(cx),
        cy: canon_f64(cy),
        k1: canon_f64(k1),
        seed,
        mean_reprojection_error_px,
        max_reprojection_error_px: canon_f64(max_err_px),
        inlier_tracks,
        outlier_tracks,
        frames: solved_frames,
        points: solved_points,
    })
}
