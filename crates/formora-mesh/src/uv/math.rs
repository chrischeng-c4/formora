//! Deterministic 2D/3D math helpers using `libm` for UV operations.
use formora_core::mesh::topology::{Domain, Face, Mesh};
use std::collections::BTreeMap;
use std::f64::consts::PI;

pub const AREA_EPS: f64 = 1e-15;
pub const OVERLAP_AREA_EPS: f64 = 1e-12;
pub const ZERO_LEN_EPS: f64 = 1e-15;
pub const ANGLE_EPS_DEGREES: f64 = 1e-12;
pub const DENSE_SOLVER_LIMIT: usize = 200;

#[inline]
pub fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub fn add3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
pub fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
pub fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
pub fn norm3(v: [f64; 3]) -> f64 {
    libm::sqrt(dot3(v, v))
}

#[inline]
pub fn normalize3(v: [f64; 3]) -> Option<[f64; 3]> {
    let n = norm3(v);
    if n <= ZERO_LEN_EPS {
        None
    } else {
        Some([v[0] / n, v[1] / n, v[2] / n])
    }
}

#[inline]
pub fn cross2(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

#[inline]
pub fn tri_signed_area_2d(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    0.5 * ((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1]))
}

#[inline]
pub fn tri_area_3d(p0: [f64; 3], p1: [f64; 3], p2: [f64; 3]) -> f64 {
    0.5 * norm3(cross3(sub3(p1, p0), sub3(p2, p0)))
}

/// Newell area-weighted normal for a mesh face.
pub fn face_normal_unit(mesh: &Mesh, face: Face) -> Option<[f64; 3]> {
    let pts: Vec<[f64; 3]> = mesh
        .face_corners(face)
        .map(|c| mesh.position(mesh.corner_vertex(c)))
        .collect();
    let mut n = [0.0; 3];
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        n[0] += (a[1] - b[1]) * (a[2] + b[2]);
        n[1] += (a[2] - b[2]) * (a[0] + b[0]);
        n[2] += (a[0] - b[0]) * (a[1] + b[1]);
    }
    normalize3(n)
}

/// Right-handed orthonormal basis `(tangent, bitangent)` perpendicular to unit normal `n`.
pub fn tangent_basis(n: [f64; 3]) -> ([f64; 3], [f64; 3]) {
    let helper = if n[2].abs() < 0.9 {
        [0.0, 0.0, 1.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let t = normalize3(cross3(helper, n)).unwrap_or([1.0, 0.0, 0.0]);
    let b = normalize3(cross3(n, t)).unwrap_or([0.0, 1.0, 0.0]);
    (t, b)
}

/// Local orthonormal 2D triangle coordinates `(0, 0), (x1, 0), (x2, y2)` with `x1 > 0, y2 > 0`.
pub fn local_tri_frame(p0: [f64; 3], p1: [f64; 3], p2: [f64; 3]) -> Option<(f64, f64, f64)> {
    let e1 = sub3(p1, p0);
    let x1 = norm3(e1);
    if x1 <= ZERO_LEN_EPS {
        return None;
    }
    let x_hat = [e1[0] / x1, e1[1] / x1, e1[2] / x1];
    let e2 = sub3(p2, p0);
    let x2 = dot3(e2, x_hat);
    let perp = [
        e2[0] - x2 * x_hat[0],
        e2[1] - x2 * x_hat[1],
        e2[2] - x2 * x_hat[2],
    ];
    let y2 = norm3(perp);
    if y2 <= ZERO_LEN_EPS || 0.5 * x1 * y2 <= AREA_EPS {
        return None;
    }
    Some((x1, x2, y2))
}

/// 2x2 Jacobian `[[j00, j01], [j10, j11]]` mapping local 3D `(x, y)` to `(u, v)`.
pub fn tri_jacobian(
    x1: f64,
    x2: f64,
    y2: f64,
    uv0: [f64; 2],
    uv1: [f64; 2],
    uv2: [f64; 2],
) -> [[f64; 2]; 2] {
    let du1 = uv1[0] - uv0[0];
    let dv1 = uv1[1] - uv0[1];
    let du2 = uv2[0] - uv0[0];
    let dv2 = uv2[1] - uv0[1];
    let j00 = du1 / x1;
    let j10 = dv1 / x1;
    let j01 = (du2 - x2 * j00) / y2;
    let j11 = (dv2 - x2 * j10) / y2;
    [[j00, j01], [j10, j11]]
}

/// Singular values `s1 >= s2 >= 0` and signed determinant of a 2x2 matrix.
pub fn svd2_singular_values(j: [[f64; 2]; 2]) -> (f64, f64, f64) {
    let a = j[0][0];
    let b = j[0][1];
    let c = j[1][0];
    let d = j[1][1];
    let e = 0.5 * (a + d);
    let f = 0.5 * (a - d);
    let g = 0.5 * (b + c);
    let h = 0.5 * (b - c);
    let q = libm::sqrt(e * e + h * h);
    let r = libm::sqrt(f * f + g * g);
    let s1 = q + r;
    let s2 = (q - r).abs();
    let det = a * d - b * c;
    (s1, s2, det)
}

/// Full signed 2x2 SVD `J = U * diag(s1, s2) * V^T` with `det(U) = det(V) = +1`.
/// `s1 >= |s2|`, and `s2 < 0` iff `det(J) < 0`.
pub fn svd2_signed(j: [[f64; 2]; 2]) -> ([[f64; 2]; 2], [f64; 2], [[f64; 2]; 2]) {
    let a = j[0][0];
    let b = j[0][1];
    let c = j[1][0];
    let d = j[1][1];
    let e = 0.5 * (a + d);
    let f = 0.5 * (a - d);
    let g = 0.5 * (b + c);
    let h = 0.5 * (c - b);
    let q = libm::sqrt(e * e + h * h);
    let r = libm::sqrt(f * f + g * g);
    let s1 = q + r;
    let s2 = q - r;

    let a1 = libm::atan2(g, f); // phi + theta
    let a2 = libm::atan2(h, e); // phi - theta
    let phi = 0.5 * (a1 + a2); // U rotation
    let theta = 0.5 * (a1 - a2); // V rotation

    let (su, cu) = (libm::sin(phi), libm::cos(phi));
    let (sv, cv) = (libm::sin(theta), libm::cos(theta));
    let u = [[cu, -su], [su, cu]];
    let v = [[cv, -sv], [sv, cv]];
    (u, [s1, s2], v)
}

#[inline]
pub fn mat2_mul(a: [[f64; 2]; 2], b: [[f64; 2]; 2]) -> [[f64; 2]; 2] {
    [
        [
            a[0][0] * b[0][0] + a[0][1] * b[1][0],
            a[0][0] * b[0][1] + a[0][1] * b[1][1],
        ],
        [
            a[1][0] * b[0][0] + a[1][1] * b[1][0],
            a[1][0] * b[0][1] + a[1][1] * b[1][1],
        ],
    ]
}

#[inline]
pub fn mat2_transpose(a: [[f64; 2]; 2]) -> [[f64; 2]; 2] {
    [[a[0][0], a[1][0]], [a[0][1], a[1][1]]]
}

/// Quasi-conformal angular distortion in degrees in `[0, 90]`.
#[inline]
pub fn angle_distortion_deg(s1: f64, s2: f64) -> f64 {
    let denom = s1 + s2;
    if denom <= ZERO_LEN_EPS {
        return 0.0;
    }
    let ratio = ((s1 - s2) / denom).clamp(-1.0, 1.0);
    libm::asin(ratio) * (180.0 / PI)
}

/// Computes the exact intersection area of two 2D triangles via Sutherland-Hodgman clipping.
pub fn tri_overlap_area_2d(a: [[f64; 2]; 3], b: [[f64; 2]; 3]) -> f64 {
    let a = ensure_ccw(a);
    let b = ensure_ccw(b);
    let mut poly: Vec<[f64; 2]> = a.to_vec();
    for i in 0..3 {
        let p0 = b[i];
        let p1 = b[(i + 1) % 3];
        if poly.is_empty() {
            return 0.0;
        }
        poly = clip_halfplane(&poly, p0, p1);
    }
    if poly.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 1..(poly.len() - 1) {
        sum += tri_signed_area_2d(poly[0], poly[i], poly[i + 1]);
    }
    sum.abs()
}

fn ensure_ccw(tri: [[f64; 2]; 3]) -> [[f64; 2]; 3] {
    if tri_signed_area_2d(tri[0], tri[1], tri[2]) < 0.0 {
        [tri[0], tri[2], tri[1]]
    } else {
        tri
    }
}

fn clip_halfplane(poly: &[[f64; 2]], p0: [f64; 2], p1: [f64; 2]) -> Vec<[f64; 2]> {
    let edge = [p1[0] - p0[0], p1[1] - p0[1]];
    let side = |p: [f64; 2]| cross2(edge, [p[0] - p0[0], p[1] - p0[1]]);
    let mut out = Vec::with_capacity(poly.len() + 1);
    let n = poly.len();
    for i in 0..n {
        let cur = poly[i];
        let prev = poly[(i + n - 1) % n];
        let dc = side(cur);
        let dp = side(prev);
        let cur_in = dc >= 0.0;
        let prev_in = dp >= 0.0;
        if cur_in {
            if !prev_in {
                let denom = dp - dc;
                if denom.abs() > 1e-30 {
                    let t = (dp / denom).clamp(0.0, 1.0);
                    out.push([
                        prev[0] + t * (cur[0] - prev[0]),
                        prev[1] + t * (cur[1] - prev[1]),
                    ]);
                }
            }
            out.push(cur);
        } else if prev_in {
            let denom = dp - dc;
            if denom.abs() > 1e-30 {
                let t = (dp / denom).clamp(0.0, 1.0);
                out.push([
                    prev[0] + t * (cur[0] - prev[0]),
                    prev[1] + t * (cur[1] - prev[1]),
                ]);
            }
        }
    }
    out
}

/// Disjoint-set union-find with path halving, deterministic minimum root.
pub struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    pub fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
        }
    }

    pub fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }

    pub fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            self.parent[ra.max(rb)] = ra.min(rb);
        }
    }
}

/// Returns dihedral angle in degrees between the two distinct faces incident to a manifold edge.
pub fn edge_dihedral_degrees(
    mesh: &Mesh,
    edge: formora_core::mesh::topology::Edge,
    normals: &[Option<[f64; 3]>],
) -> Option<f64> {
    let faces = mesh.edge_faces(edge);
    if faces.len() != 2 {
        return None;
    }
    let na = normals[faces[0].index()]?;
    let nb = normals[faces[1].index()]?;
    let d = dot3(na, nb).clamp(-1.0, 1.0);
    Some(libm::acos(d) * (180.0 / PI))
}

/// Precomputes Newell unit normals indexed by `face.index()`.
pub fn compute_face_normals(mesh: &Mesh) -> Vec<Option<[f64; 3]>> {
    let mut normals = vec![None; mesh.places(Domain::Face)];
    for face in mesh.faces() {
        normals[face.index()] = face_normal_unit(mesh, face);
    }
    normals
}

/// Deterministic symmetric positive definite matrix stored as sorted row maps.
pub struct SparseSpd {
    pub n: usize,
    rows: Vec<BTreeMap<usize, f64>>,
    pub rhs: Vec<f64>,
}

impl SparseSpd {
    pub fn new(n: usize) -> Self {
        Self {
            n,
            rows: (0..n).map(|_| BTreeMap::new()).collect(),
            rhs: vec![0.0; n],
        }
    }

    pub fn add_entry(&mut self, r: usize, c: usize, val: f64) {
        if val != 0.0 {
            *self.rows[r].entry(c).or_insert(0.0) += val;
        }
    }

    /// Accumulates `w * row^T * row` and `w * row^T * target` for a sparse linear residual row.
    pub fn add_least_squares_row(&mut self, terms: &[(usize, f64)], target: f64) {
        for &(i, ai) in terms {
            self.rhs[i] += ai * target;
            for &(j, aj) in terms {
                self.add_entry(i, j, ai * aj);
            }
        }
    }

    /// Solves `A x = b` deterministically.
    /// Uses dense Cholesky for `n <= DENSE_SOLVER_LIMIT` and Jacobi-preconditioned CG otherwise.
    pub fn solve(&self) -> Option<Vec<f64>> {
        if self.n == 0 {
            return Some(Vec::new());
        }
        if self.n <= DENSE_SOLVER_LIMIT {
            self.solve_cholesky()
        } else {
            self.solve_pcg()
        }
    }

    fn solve_cholesky(&self) -> Option<Vec<f64>> {
        let n = self.n;
        let mut l = vec![0.0; n * n];
        for i in 0..n {
            for (&j, &val) in &self.rows[i] {
                if j <= i {
                    l[i * n + j] = val;
                }
            }
        }
        // In-place lower-triangular Cholesky with tiny diagonal safeguard for near-singular cases.
        for i in 0..n {
            for j in 0..=i {
                let mut sum = l[i * n + j];
                for k in 0..j {
                    sum -= l[i * n + k] * l[j * n + k];
                }
                if i == j {
                    if sum <= 1e-18 || !sum.is_finite() {
                        return self.solve_gaussian_elimination();
                    }
                    l[i * n + j] = libm::sqrt(sum);
                } else {
                    l[i * n + j] = sum / l[j * n + j];
                }
            }
        }
        let mut y = vec![0.0; n];
        for i in 0..n {
            let mut sum = self.rhs[i];
            for k in 0..i {
                sum -= l[i * n + k] * y[k];
            }
            y[i] = sum / l[i * n + i];
        }
        let mut x = vec![0.0; n];
        for i in (0..n).rev() {
            let mut sum = y[i];
            for k in (i + 1)..n {
                sum -= l[k * n + i] * x[k];
            }
            x[i] = sum / l[i * n + i];
        }
        x.iter().all(|v| v.is_finite()).then_some(x)
    }

    fn solve_gaussian_elimination(&self) -> Option<Vec<f64>> {
        let n = self.n;
        let mut a = vec![0.0; n * (n + 1)];
        for i in 0..n {
            for (&j, &val) in &self.rows[i] {
                a[i * (n + 1) + j] = val;
            }
            a[i * (n + 1) + n] = self.rhs[i];
        }
        let stride = n + 1;
        for col in 0..n {
            let mut pivot = col;
            let mut best = a[col * stride + col].abs();
            for row in (col + 1)..n {
                let v = a[row * stride + col].abs();
                if v > best {
                    best = v;
                    pivot = row;
                }
            }
            if best <= 1e-18 {
                return None;
            }
            if pivot != col {
                for k in col..stride {
                    a.swap(col * stride + k, pivot * stride + k);
                }
            }
            let diag = a[col * stride + col];
            for row in (col + 1)..n {
                let factor = a[row * stride + col] / diag;
                if factor != 0.0 {
                    for k in col..stride {
                        a[row * stride + k] -= factor * a[col * stride + k];
                    }
                }
            }
        }
        let mut x = vec![0.0; n];
        for i in (0..n).rev() {
            let mut sum = a[i * stride + n];
            for k in (i + 1)..n {
                sum -= a[i * stride + k] * x[k];
            }
            x[i] = sum / a[i * stride + i];
        }
        x.iter().all(|v| v.is_finite()).then_some(x)
    }

    fn solve_pcg(&self) -> Option<Vec<f64>> {
        let n = self.n;
        let mut inv_diag = vec![1.0; n];
        for (i, slot) in inv_diag.iter_mut().enumerate() {
            let d = self.rows[i].get(&i).copied().unwrap_or(0.0);
            if d > 1e-18 {
                *slot = 1.0 / d;
            }
        }
        let mut x = vec![0.0; n];
        let mut r = self.rhs.clone();
        let b_norm = libm::sqrt(r.iter().map(|v| v * v).sum::<f64>()).max(1.0);
        let tol = 1e-12 * b_norm;
        let mut z: Vec<f64> = r.iter().zip(&inv_diag).map(|(ri, d)| ri * d).collect();
        let mut p = z.clone();
        let mut rz: f64 = r.iter().zip(&z).map(|(ri, zi)| ri * zi).sum();
        let max_iter = (10 * n).max(2000);
        let mut ap = vec![0.0; n];
        for _ in 0..max_iter {
            let r_norm = libm::sqrt(r.iter().map(|v| v * v).sum::<f64>());
            if r_norm <= tol {
                break;
            }
            for (i, api) in ap.iter_mut().enumerate() {
                let mut sum = 0.0;
                for (&j, &val) in &self.rows[i] {
                    sum += val * p[j];
                }
                *api = sum;
            }
            let pap: f64 = p.iter().zip(&ap).map(|(pi, api)| pi * api).sum();
            if pap <= 1e-30 {
                break;
            }
            let alpha = rz / pap;
            for i in 0..n {
                x[i] += alpha * p[i];
                r[i] -= alpha * ap[i];
            }
            let r_norm_after = libm::sqrt(r.iter().map(|v| v * v).sum::<f64>());
            if r_norm_after <= tol {
                break;
            }
            let mut rz_new = 0.0;
            for i in 0..n {
                z[i] = r[i] * inv_diag[i];
                rz_new += r[i] * z[i];
            }
            if rz.abs() <= 1e-30 {
                break;
            }
            let beta = rz_new / rz;
            rz = rz_new;
            for i in 0..n {
                p[i] = z[i] + beta * p[i];
            }
        }
        x.iter().all(|v| v.is_finite()).then_some(x)
    }
}
