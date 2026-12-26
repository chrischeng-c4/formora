//! Exact symbolically perturbed (SoS) `+X` ray winding classification and attribute interpolation.

use super::arrangement::{Arrangement, InputTri, SubTri};
use super::predicates::{BigRat, BigUint, PlaneKey, Rat3};
use formora_core::mesh::topology::{AttributeType, Corner, Domain, Mesh, Value as Attr};
use std::collections::BTreeMap;

/// Boolean operation mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BooleanOp {
    Union,
    Difference,
    Intersect,
    SelfUnion,
}

/// An emitted triangle ready for deterministic mesh construction.
#[derive(Clone, Debug)]
pub struct EmittedTri {
    /// Vertex IDs in [`Arrangement::pool`], oriented CCW outward.
    pub verts: [u32; 3],
    /// Index into `arrangement.input_tris` for attribute provenance.
    pub source_tri: usize,
    /// True if this emitted triangle is reversed relative to its source triangle's outward winding.
    pub flipped_from_source: bool,
    /// Canonical plane key (for deterministic sorting).
    pub plane: PlaneKey,
}

/// YZ-plane BVH over one operand's non-X-parallel triangles for fast exact winding queries.
struct RayBvhNode {
    min_y: f64,
    max_y: f64,
    min_z: f64,
    max_z: f64,
    max_x: f64,
    left: usize,
    right: usize,
    start: usize,
    count: usize,
}

struct RayTri {
    input_idx: usize,
    min_y: f64,
    max_y: f64,
    min_z: f64,
    max_z: f64,
    max_x: f64,
    /// Sign of `(b.y - a.y)*(c.z - a.z) - (b.z - a.z)*(c.y - a.y)` (`+1` or `-1`).
    nx_sign: i8,
    /// True when exact plane equation uses `a*x + b*y + c*z + d = 0` with `a != 0`.
    pos_f64: [[f64; 3]; 3],
}

pub struct WindingAccel {
    tris: Vec<RayTri>,
    nodes: Vec<RayBvhNode>,
    order: Vec<usize>,
}

impl WindingAccel {
    pub fn build(arr: &Arrangement, operand: u8) -> Self {
        let mut tris = Vec::new();
        for (idx, t) in arr.input_tris.iter().enumerate() {
            if t.operand != operand {
                continue;
            }
            // Skip triangles strictly parallel to the X axis (plane.0[0] == 0).
            let nx_raw_sign = if t.flipped {
                -t.plane.0[0].sign()
            } else {
                t.plane.0[0].sign()
            };
            if nx_raw_sign == 0 {
                continue;
            }
            let p = &t.pos_f64;
            let mut min_y = p[0][1].min(p[1][1]).min(p[2][1]);
            let mut max_y = p[0][1].max(p[1][1]).max(p[2][1]);
            let mut min_z = p[0][2].min(p[1][2]).min(p[2][2]);
            let mut max_z = p[0][2].max(p[1][2]).max(p[2][2]);
            let mut max_x = p[0][0].max(p[1][0]).max(p[2][0]);
            let sy = min_y.abs().max(max_y.abs()).max(1.0) * 1e-11;
            let sz = min_z.abs().max(max_z.abs()).max(1.0) * 1e-11;
            let sx = p[0][0].abs().max(p[1][0].abs()).max(p[2][0].abs()).max(1.0) * 1e-11;
            min_y -= sy;
            max_y += sy;
            min_z -= sz;
            max_z += sz;
            max_x += sx;
            tris.push(RayTri {
                input_idx: idx,
                min_y,
                max_y,
                min_z,
                max_z,
                max_x,
                nx_sign: nx_raw_sign,
                pos_f64: *p,
            });
        }
        let mut order: Vec<usize> = (0..tris.len()).collect();
        let mut nodes = Vec::new();
        if !order.is_empty() {
            Self::build_node(&tris, &mut order, &mut nodes, 0, tris.len());
        }
        Self { tris, nodes, order }
    }

    fn build_node(
        tris: &[RayTri],
        order: &mut [usize],
        nodes: &mut Vec<RayBvhNode>,
        start: usize,
        end: usize,
    ) -> usize {
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        let mut min_z = f64::INFINITY;
        let mut max_z = f64::NEG_INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        for &i in &order[start..end] {
            let t = &tris[i];
            min_y = min_y.min(t.min_y);
            max_y = max_y.max(t.max_y);
            min_z = min_z.min(t.min_z);
            max_z = max_z.max(t.max_z);
            max_x = max_x.max(t.max_x);
        }
        let node_idx = nodes.len();
        nodes.push(RayBvhNode {
            min_y,
            max_y,
            min_z,
            max_z,
            max_x,
            left: usize::MAX,
            right: usize::MAX,
            start,
            count: end - start,
        });
        if end - start <= 8 {
            return node_idx;
        }
        let split_y = (max_y - min_y) >= (max_z - min_z);
        let mid = start + (end - start) / 2;
        order[start..end].select_nth_unstable_by(mid - start, |&a, &b| {
            let ca = if split_y {
                tris[a].min_y + tris[a].max_y
            } else {
                tris[a].min_z + tris[a].max_z
            };
            let cb = if split_y {
                tris[b].min_y + tris[b].max_y
            } else {
                tris[b].min_z + tris[b].max_z
            };
            ca.total_cmp(&cb).then_with(|| a.cmp(&b))
        });
        let left = Self::build_node(tris, order, nodes, start, mid);
        let right = Self::build_node(tris, order, nodes, mid, end);
        nodes[node_idx].left = left;
        nodes[node_idx].right = right;
        nodes[node_idx].count = 0;
        node_idx
    }

    /// Computes exact `(winding_pos, winding_neg)` across `sub` for this operand.
    pub fn winding_pair(&self, arr: &Arrangement, sub: &SubTri, delta_w: i64) -> (i64, i64) {
        let p = &sub.centroid;
        let px = p[0].to_f64();
        let py = p[1].to_f64();
        let pz = p[2].to_f64();
        let pad_x = px.abs().max(1.0) * 1e-11;
        let pad_y = py.abs().max(1.0) * 1e-11;
        let pad_z = pz.abs().max(1.0) * 1e-11;

        let mut w = 0i64;
        if !self.nodes.is_empty() {
            let mut stack = vec![0usize];
            while let Some(ni) = stack.pop() {
                let node = &self.nodes[ni];
                if node.max_x < px - pad_x
                    || node.max_y < py - pad_y
                    || node.min_y > py + pad_y
                    || node.max_z < pz - pad_z
                    || node.min_z > pz + pad_z
                {
                    continue;
                }
                if node.count > 0 {
                    for &ti in &self.order[node.start..node.start + node.count] {
                        let rt = &self.tris[ti];
                        if rt.max_x < px - pad_x
                            || rt.max_y < py - pad_y
                            || rt.min_y > py + pad_y
                            || rt.max_z < pz - pad_z
                            || rt.min_z > pz + pad_z
                        {
                            continue;
                        }
                        let tri = &arr.input_tris[rt.input_idx];
                        if tri.plane == sub.plane {
                            continue;
                        }
                        if ray_hits_triangle_sos(arr, tri, rt, p, [px, py, pz]) {
                            w += rt.nx_sign as i64;
                        }
                    }
                } else {
                    stack.push(node.left);
                    stack.push(node.right);
                }
            }
        }

        // Determine whether the perturbed ray `p + (0+, eps, eps^2)` starts on the +N or -N side.
        let nx_s = sub.plane.0[0].sign();
        let on_pos_side = if nx_s != 0 {
            nx_s > 0
        } else {
            let ny_s = sub.plane.0[1].sign();
            if ny_s != 0 {
                ny_s > 0
            } else {
                sub.plane.0[2].sign() > 0
            }
        };

        if on_pos_side {
            (w, w + delta_w)
        } else {
            (w - delta_w, w)
        }
    }
}

/// Exact SoS `+X` ray-triangle intersection test (with fast f64 error-bound filter).
fn ray_hits_triangle_sos(
    arr: &Arrangement,
    tri: &InputTri,
    rt: &RayTri,
    p: &Rat3,
    pf: [f64; 3],
) -> bool {
    let target = rt.nx_sign;

    // Fast f64 edge-sign check in YZ plane.
    let mut inside_certain = true;
    let fp = &rt.pos_f64;
    for (i, j) in [(0, 1), (1, 2), (2, 0)] {
        let vy = fp[j][1] - fp[i][1];
        let vz = fp[j][2] - fp[i][2];
        let py = pf[1] - fp[i][1];
        let pz = pf[2] - fp[i][2];
        let l = vy * pz;
        let r = vz * py;
        let det = l - r;
        let mag = (l.abs() + r.abs()).max(1.0);
        let tol = 1e-12 * mag;
        if det.abs() <= tol {
            inside_certain = false;
            break;
        }
        let s = if det > 0.0 { 1 } else { -1 };
        if s != target {
            return false;
        }
    }

    if inside_certain {
        // Fast f64 plane-side test along +X:
        // Since nx_sign = sign(n.x), `n . (x_hit - p) = 0` means `x_hit > p.x` iff
        // `sign(n . (a - p)) == sign(n.x)` (for any vertex a of the triangle).
        let ap = [fp[0][0] - pf[0], fp[0][1] - pf[1], fp[0][2] - pf[2]];
        let dot = tri.normal_f64[0] * ap[0] + tri.normal_f64[1] * ap[1] + tri.normal_f64[2] * ap[2];
        let scale = tri.normal_f64[0].abs() * ap[0].abs()
            + tri.normal_f64[1].abs() * ap[1].abs()
            + tri.normal_f64[2].abs() * ap[2].abs();
        let tol = 1e-11 * scale.max(1.0);
        if dot.abs() > tol {
            let dot_s = if dot > 0.0 { 1 } else { -1 };
            return dot_s == target;
        }
    }

    // Exact BigRat + SoS fallback: p_eps = (p.x, p.y + eps, p.z + eps^2).
    let va = &arr.pool.exact[tri.verts[0] as usize];
    let vb = &arr.pool.exact[tri.verts[1] as usize];
    let vc = &arr.pool.exact[tri.verts[2] as usize];
    let verts = [va, vb, vc];
    for (i, j) in [(0, 1), (1, 2), (2, 0)] {
        let u = verts[i];
        let v = verts[j];
        let dy = v[1].sub_ref(&u[1]);
        let dz = v[2].sub_ref(&u[2]);
        let py = p[1].sub_ref(&u[1]);
        let pz = p[2].sub_ref(&u[2]);
        let c0 = dy.mul_ref(&pz).sub_ref(&dz.mul_ref(&py)).sign();
        let s = if c0 != 0 {
            c0
        } else {
            // Coefficient of eps is -dz.
            let c1 = -dz.sign();
            if c1 != 0 {
                c1
            } else {
                // Coefficient of eps^2 is +dy.
                dy.sign()
            }
        };
        if s != target {
            return false;
        }
    }

    // Exact x_hit > p.x test:
    // Plane equation: a*x + b*y + c*z + d = 0 with a != 0.
    // `x_hit = -(b*p.y + c*p.z + d) / a`, so `x_hit - p.x = -eval(p) / a`.
    // Therefore `x_hit > p.x` iff `sign(eval(p)) * sign(a) < 0`.
    let eval_s = tri.plane.eval(p).sign();
    let a_s = tri.plane.0[0].sign();
    eval_s * a_s < 0
}

/// Classifies all sub-triangles of `arr` according to `op` and selects winning source triangles.
pub fn classify(arr: &Arrangement, op: BooleanOp) -> Vec<EmittedTri> {
    let accel_a = WindingAccel::build(arr, 0);
    let accel_b = if op == BooleanOp::SelfUnion {
        None
    } else {
        Some(WindingAccel::build(arr, 1))
    };

    let mut emitted = Vec::new();
    for sub in &arr.sub_tris {
        let (wa_pos, wa_neg) = accel_a.winding_pair(arr, sub, sub.delta_w_a);
        let (out_pos, out_neg) = match op {
            BooleanOp::SelfUnion => (wa_pos > 0, wa_neg > 0),
            BooleanOp::Union => {
                let (wb_pos, wb_neg) = accel_b.as_ref().expect("operand B accel").winding_pair(
                    arr,
                    sub,
                    sub.delta_w_b,
                );
                ((wa_pos > 0) || (wb_pos > 0), (wa_neg > 0) || (wb_neg > 0))
            }
            BooleanOp::Intersect => {
                let (wb_pos, wb_neg) = accel_b.as_ref().expect("operand B accel").winding_pair(
                    arr,
                    sub,
                    sub.delta_w_b,
                );
                ((wa_pos > 0) && (wb_pos > 0), (wa_neg > 0) && (wb_neg > 0))
            }
            BooleanOp::Difference => {
                let (wb_pos, wb_neg) = accel_b.as_ref().expect("operand B accel").winding_pair(
                    arr,
                    sub,
                    sub.delta_w_b,
                );
                ((wa_pos > 0) && (wb_pos <= 0), (wa_neg > 0) && (wb_neg <= 0))
            }
        };

        if out_pos == out_neg {
            continue;
        }
        let emit_pos = out_neg && !out_pos;
        let mut verts = sub.verts;
        if !emit_pos {
            verts.swap(1, 2);
        }
        let source_tri = choose_source_triangle(arr, sub, emit_pos, op);
        let src = &arr.input_tris[source_tri];
        // Source outward normal is +plane.normal iff !src.flipped.
        let src_is_pos = !src.flipped;
        let flipped_from_source = src_is_pos != emit_pos;
        emitted.push(EmittedTri {
            verts,
            source_tri,
            flipped_from_source,
            plane: sub.plane.clone(),
        });
    }

    emitted
}

/// Deterministic winning source triangle for attribute inheritance.
/// Prefers matching normal direction, then operand A (target), then smallest source face index.
fn choose_source_triangle(arr: &Arrangement, sub: &SubTri, emit_pos: bool, op: BooleanOp) -> usize {
    let want_flipped = !emit_pos;
    *sub.covering
        .iter()
        .min_by_key(|&&idx| {
            let t = &arr.input_tris[idx];
            let orient_rank = if t.flipped == want_flipped { 0u8 } else { 1u8 };
            let operand_rank = if op == BooleanOp::Difference && !emit_pos {
                // In difference cavity walls, the cutting face comes from tool B.
                if t.operand == 1 { 0u8 } else { 1u8 }
            } else {
                t.operand
            };
            (orient_rank, operand_rank, t.source_face.index(), idx)
        })
        .expect("sub-triangle must have at least one covering input triangle")
}

/// Interpolated attribute metadata across the two input operands.
#[derive(Clone, Debug)]
pub struct MergedLayer {
    pub name: String,
    pub domain: Domain,
    pub kind: AttributeType,
}

/// Collects compatible attribute layers from `mesh_a` (and optionally `mesh_b`).
/// Layers with conflicting domain or type between `mesh_a` and `mesh_b` keep `mesh_a`'s schema.
pub fn collect_merged_layers(mesh_a: &Mesh, mesh_b: Option<&Mesh>) -> Vec<MergedLayer> {
    let mut map: BTreeMap<String, MergedLayer> = BTreeMap::new();
    for layer in mesh_a.layers() {
        if layer.domain == Domain::Face || layer.domain == Domain::Corner {
            map.insert(
                layer.name.clone(),
                MergedLayer {
                    name: layer.name,
                    domain: layer.domain,
                    kind: layer.kind,
                },
            );
        }
    }
    if let Some(mb) = mesh_b {
        for layer in mb.layers() {
            if layer.domain == Domain::Face || layer.domain == Domain::Corner {
                map.entry(layer.name.clone()).or_insert(MergedLayer {
                    name: layer.name,
                    domain: layer.domain,
                    kind: layer.kind,
                });
            }
        }
    }
    map.into_values().collect()
}

/// Computes barycentric coordinates `(w0, w1, w2)` of `p` relative to triangle `(a, b, c)`.
pub fn barycentric(p: [f64; 3], a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> [f64; 3] {
    let v0 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let v1 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let v2 = [p[0] - a[0], p[1] - a[1], p[2] - a[2]];
    let d00 = dot3_f64(v0, v0);
    let d01 = dot3_f64(v0, v1);
    let d11 = dot3_f64(v1, v1);
    let d20 = dot3_f64(v2, v0);
    let d21 = dot3_f64(v2, v1);
    let denom = d00 * d11 - d01 * d01;
    if denom.abs() <= 1e-30 || !denom.is_finite() {
        return [1.0, 0.0, 0.0];
    }
    let w1 = (d11 * d20 - d01 * d21) / denom;
    let w2 = (d00 * d21 - d01 * d20) / denom;
    let w0 = 1.0 - w1 - w2;
    if w0.is_finite() && w1.is_finite() && w2.is_finite() {
        [w0, w1, w2]
    } else {
        [1.0, 0.0, 0.0]
    }
}

#[inline]
fn dot3_f64(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Copies face attributes and interpolates corner attributes from source triangle onto emitted face corners.
pub fn transfer_attributes(
    out_mesh: &mut Mesh,
    out_face: formora_core::mesh::topology::Face,
    out_corners: &[Corner; 3],
    emitted: &EmittedTri,
    arr: &Arrangement,
    source_mesh: &Mesh,
    layers: &[MergedLayer],
) {
    let src_tri = &arr.input_tris[emitted.source_tri];
    let src_pts = src_tri.pos_f64;
    let is_normal = |name: &str| name == "normal";

    for layer in layers {
        let Some(src_layer) = source_mesh
            .layers()
            .into_iter()
            .find(|l| l.name == layer.name && l.domain == layer.domain && l.kind == layer.kind)
        else {
            continue;
        };
        let _ = src_layer;
        match layer.domain {
            Domain::Face => {
                if let Ok(val) = source_mesh.value(&layer.name, src_tri.source_face) {
                    let _ = out_mesh.set_value(&layer.name, out_face, val);
                }
            }
            Domain::Corner => {
                let src_vals: Vec<Attr> = src_tri
                    .source_corners
                    .iter()
                    .filter_map(|&c| source_mesh.value(&layer.name, c).ok())
                    .collect();
                if src_vals.len() != 3 {
                    continue;
                }
                for (k, &out_corner) in out_corners.iter().enumerate() {
                    let p = arr.pool.pos_f64[emitted.verts[k] as usize];
                    let w = barycentric(p, src_pts[0], src_pts[1], src_pts[2]);
                    let val = interpolate_attr(
                        &src_vals,
                        w,
                        emitted.flipped_from_source && is_normal(&layer.name),
                        is_normal(&layer.name),
                    );
                    let _ = out_mesh.set_value(&layer.name, out_corner, val);
                }
            }
            _ => {}
        }
    }
}

fn interpolate_attr(vals: &[Attr], w: [f64; 3], negate_vec3: bool, normalize_vec3: bool) -> Attr {
    match (&vals[0], &vals[1], &vals[2]) {
        (Attr::F64(a), Attr::F64(b), Attr::F64(c)) => {
            let v = a * w[0] + b * w[1] + c * w[2];
            Attr::F64(if v.is_finite() { v } else { *a })
        }
        (Attr::Vec2(a), Attr::Vec2(b), Attr::Vec2(c)) => Attr::Vec2([
            finite_or(a[0] * w[0] + b[0] * w[1] + c[0] * w[2], a[0]),
            finite_or(a[1] * w[0] + b[1] * w[1] + c[1] * w[2], a[1]),
        ]),
        (Attr::Vec3(a), Attr::Vec3(b), Attr::Vec3(c)) => {
            let mut v = [
                finite_or(a[0] * w[0] + b[0] * w[1] + c[0] * w[2], a[0]),
                finite_or(a[1] * w[0] + b[1] * w[1] + c[1] * w[2], a[1]),
                finite_or(a[2] * w[0] + b[2] * w[1] + c[2] * w[2], a[2]),
            ];
            if normalize_vec3 {
                let len = libm::sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
                if len > 0.0 && len.is_finite() {
                    let s = if negate_vec3 { -1.0 / len } else { 1.0 / len };
                    v = [v[0] * s, v[1] * s, v[2] * s];
                }
            }
            Attr::Vec3(v)
        }
        (Attr::Vec4(a), Attr::Vec4(b), Attr::Vec4(c)) => Attr::Vec4([
            finite_or(a[0] * w[0] + b[0] * w[1] + c[0] * w[2], a[0]),
            finite_or(a[1] * w[0] + b[1] * w[1] + c[1] * w[2], a[1]),
            finite_or(a[2] * w[0] + b[2] * w[1] + c[2] * w[2], a[2]),
            finite_or(a[3] * w[0] + b[3] * w[1] + c[3] * w[2], a[3]),
        ]),
        _ => {
            // Discrete attribute: pick corner with largest barycentric weight (ties break to lowest index).
            let mut best = 0;
            if w[1] > w[best] {
                best = 1;
            }
            if w[2] > w[best] {
                best = 2;
            }
            vals[best].clone()
        }
    }
}

#[inline]
fn finite_or(v: f64, fallback: f64) -> f64 {
    if v.is_finite() { v } else { fallback }
}

/// Ensures `BigRat`/`BigUint` unused warning is avoided if future callers expand this module.
#[allow(dead_code)]
fn _keep_imports(_: &BigRat, _: &BigUint) {}
