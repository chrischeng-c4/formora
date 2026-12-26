//! Exact plane-grouped triangle arrangement for solid CSG booleans.
//!
//! All coordinates use canonical exact `BigRat` points deduplicated globally in [`VertexPool`],
//! ensuring conformal meshes with zero T-junctions and deterministic output ordering.

use super::predicates::{
    BigRat, BigUint, PlaneKey, Rat2, Rat3, TriPlaneHit, canonical_plane,
    clip_segment_to_triangle_2d, intersect_tri_plane, orient2d_rat, orient2d_value,
    point_in_or_on_triangle_rat, point_on_segment_rat, point_strictly_in_polygon_rat,
    point_strictly_in_triangle_rat, polygon_area2_rat, project_3d, segment_param,
    segment_proper_or_touch_intersect,
};
use crate::triangulate;
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Corner, Domain, Face, Mesh};
use formora_core::operation::Result;
use glam::DMat4;
use serde_json::{Map, json};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// Maximum faces permitted per input mesh before boolean evaluation.
pub const MAX_INPUT_FACES: usize = 500_000;

/// Maximum offending edge IDs included in a `mesh.boolean_not_closed` error message/details.
const MAX_REPORTED_EDGES: usize = 16;

/// Validates that `mesh` is within the face limit and is closed and consistently orientable.
///
/// Checks face count strictly before triangulating or allocating boolean buffers.
pub fn validate_input_mesh(mesh: &Mesh, path: &str) -> Result<()> {
    let face_count = mesh.count(Domain::Face);
    if face_count > MAX_INPUT_FACES {
        return Err(Error::new(
            Code::MeshLimitExceeded,
            path,
            format!("input mesh has {face_count} faces, exceeding the limit of {MAX_INPUT_FACES}"),
        )
        .hint("simplify or split the mesh to at most 500,000 faces before running boolean"));
    }

    let mut bad_edges: Vec<String> = Vec::new();
    let mut total_bad = 0usize;
    for edge in mesh.edges() {
        let corners = mesh.edge_corners(edge);
        let invalid = match corners.len() {
            2 => mesh.corner_vertex(corners[0]) == mesh.corner_vertex(corners[1]),
            _ => true,
        };
        if invalid {
            total_bad += 1;
            if bad_edges.len() < MAX_REPORTED_EDGES {
                bad_edges.push(mesh.id(edge));
            }
        }
    }

    if total_bad > 0 {
        let omitted = total_bad.saturating_sub(bad_edges.len());
        let mut details = Map::new();
        details.insert("edges".to_owned(), json!(bad_edges));
        details.insert("total_edges".to_owned(), json!(total_bad));
        if omitted > 0 {
            details.insert("omitted".to_owned(), json!(omitted));
        }
        let preview = bad_edges.join(", ");
        let suffix = if omitted > 0 {
            format!(" (and {omitted} more)")
        } else {
            String::new()
        };
        return Err(Error::new(
            Code::MeshBooleanNotClosed,
            path,
            format!("input mesh is not closed or orientable; offending edges: {preview}{suffix}"),
        )
        .hint("ensure every edge has exactly two incident faces with opposite winding")
        .details(details));
    }

    Ok(())
}

/// Global canonical exact 3D vertex pool.
#[derive(Clone, Debug, Default)]
pub struct VertexPool {
    map: BTreeMap<Rat3, u32>,
    pub exact: Vec<Rat3>,
    pub pos_f64: Vec<[f64; 3]>,
}

impl VertexPool {
    pub fn insert(&mut self, p: Rat3) -> u32 {
        if let Some(&id) = self.map.get(&p) {
            return id;
        }
        let id = self.exact.len() as u32;
        let approx = [p[0].to_f64(), p[1].to_f64(), p[2].to_f64()];
        self.map.insert(p.clone(), id);
        self.exact.push(p);
        self.pos_f64.push(approx);
        id
    }

    pub fn insert_f64(&mut self, p: [f64; 3]) -> Result<u32> {
        let x = BigRat::from_f64(p[0]).ok_or_else(|| {
            Error::new(
                Code::MeshInvalidValue,
                "/mesh",
                "non-finite vertex x coordinate",
            )
        })?;
        let y = BigRat::from_f64(p[1]).ok_or_else(|| {
            Error::new(
                Code::MeshInvalidValue,
                "/mesh",
                "non-finite vertex y coordinate",
            )
        })?;
        let z = BigRat::from_f64(p[2]).ok_or_else(|| {
            Error::new(
                Code::MeshInvalidValue,
                "/mesh",
                "non-finite vertex z coordinate",
            )
        })?;
        Ok(self.insert([x, y, z]))
    }

    /// Lifts a 2D point `(u, v)` back to exact 3D on `plane` and inserts it into the pool.
    pub fn insert_on_plane(
        &mut self,
        plane: &PlaneKey,
        axis: usize,
        flip_2d: bool,
        uv: &Rat2,
    ) -> u32 {
        let (c1, c2) = if flip_2d {
            (&uv[1], &uv[0])
        } else {
            (&uv[0], &uv[1])
        };
        let a = BigRat::from_parts(plane.0[0].clone(), BigUint::one());
        let b = BigRat::from_parts(plane.0[1].clone(), BigUint::one());
        let c = BigRat::from_parts(plane.0[2].clone(), BigUint::one());
        let d = BigRat::from_parts(plane.0[3].clone(), BigUint::one());
        let p = match axis {
            0 => {
                // x = -(b*y + c*z + d) / a
                let y = c1.clone();
                let z = c2.clone();
                let x = b
                    .mul_ref(&y)
                    .add_ref(&c.mul_ref(&z))
                    .add_ref(&d)
                    .neg_ref()
                    .div_ref(&a);
                [x, y, z]
            }
            1 => {
                // y = -(a*x + c*z + d) / b
                let z = c1.clone();
                let x = c2.clone();
                let y = a
                    .mul_ref(&x)
                    .add_ref(&c.mul_ref(&z))
                    .add_ref(&d)
                    .neg_ref()
                    .div_ref(&b);
                [x, y, z]
            }
            _ => {
                // z = -(a*x + b*y + d) / c
                let x = c1.clone();
                let y = c2.clone();
                let z = a
                    .mul_ref(&x)
                    .add_ref(&b.mul_ref(&y))
                    .add_ref(&d)
                    .neg_ref()
                    .div_ref(&c);
                [x, y, z]
            }
        };
        self.insert(p)
    }
}

/// An input triangle after triangulation and optional transform.
#[derive(Clone, Debug)]
pub struct InputTri {
    /// 0 = target (A), 1 = tool (B).
    pub operand: u8,
    /// Original face handle in its source mesh.
    pub source_face: Face,
    /// Original three corners in the source mesh (in the winding order of `verts`).
    pub source_corners: [Corner; 3],
    /// Exact vertex IDs in [`VertexPool`], in CCW outward order.
    pub verts: [u32; 3],
    /// Canonical plane key.
    pub plane: PlaneKey,
    /// True if the triangle's outward normal is `-plane.normal`.
    pub flipped: bool,
    /// Padded f64 AABB for conservative broadphase overlap checks.
    pub aabb_min: [f64; 3],
    pub aabb_max: [f64; 3],
    /// Cached f64 vertex positions.
    pub pos_f64: [[f64; 3]; 3],
    /// Original un-flipped f64 normal direction (cross product).
    pub normal_f64: [f64; 3],
}

/// An atomic sub-triangle on a canonical plane, oriented CCW with `+plane.normal`.
#[derive(Clone, Debug)]
pub struct SubTri {
    pub plane: PlaneKey,
    /// Exact vertex IDs in [`VertexPool`], oriented so `(v1 - v0) x (v2 - v0)` points along `+plane.normal`.
    pub verts: [u32; 3],
    /// Exact 3D centroid of the sub-triangle.
    pub centroid: Rat3,
    /// Indices into `input_tris` that cover this sub-triangle.
    pub covering: Vec<usize>,
    /// Net winding delta for operand 0 (`count(A_pos) - count(A_neg)`).
    pub delta_w_a: i64,
    /// Net winding delta for operand 1 (`count(B_pos) - count(B_neg)`).
    pub delta_w_b: i64,
}

/// Result of arranging all input triangles across canonical planes.
pub struct Arrangement {
    pub pool: VertexPool,
    pub input_tris: Vec<InputTri>,
    pub sub_tris: Vec<SubTri>,
}

/// Triangulates `mesh`, applies `transform` (reversing winding if `det < 0`),
/// and appends its non-degenerate triangles to `pool` and `out`.
pub fn collect_input_tris(
    mesh: &Mesh,
    operand: u8,
    transform: Option<DMat4>,
    pool: &mut VertexPool,
    out: &mut Vec<InputTri>,
) -> Result<()> {
    let tri = triangulate(mesh);
    let reverse = transform.is_some_and(|m| {
        let cols = [
            m.x_axis.truncate(),
            m.y_axis.truncate(),
            m.z_axis.truncate(),
        ];
        glam::DMat3::from_cols(cols[0], cols[1], cols[2]).determinant() < 0.0
    });
    let mut vert_cache: BTreeMap<u32, u32> = BTreeMap::new();
    for mut corners in tri.triangles {
        if reverse {
            corners.swap(1, 2);
        }
        let mut vids = [0u32; 3];
        for (i, c) in corners.iter().enumerate() {
            let v = mesh.corner_vertex(*c);
            let key = v.index() as u32;
            let vid = if let Some(&cached) = vert_cache.get(&key) {
                cached
            } else {
                let raw = mesh.position(v);
                let p = match transform {
                    Some(m) => {
                        let tp = m.transform_point3(glam::DVec3::from_array(raw));
                        [tp.x, tp.y, tp.z]
                    }
                    None => raw,
                };
                if !p.iter().all(|x| x.is_finite()) {
                    return Err(Error::new(
                        Code::MeshInvalidValue,
                        "/mesh",
                        "transformed vertex coordinate is not finite",
                    ));
                }
                let inserted = pool.insert_f64(p)?;
                vert_cache.insert(key, inserted);
                inserted
            };
            vids[i] = vid;
        }
        if vids[0] == vids[1] || vids[1] == vids[2] || vids[2] == vids[0] {
            continue;
        }
        let p0 = &pool.exact[vids[0] as usize];
        let p1 = &pool.exact[vids[1] as usize];
        let p2 = &pool.exact[vids[2] as usize];
        let Some((plane, flipped)) = canonical_plane(p0, p1, p2) else {
            continue;
        };
        let pos_f64 = [
            pool.pos_f64[vids[0] as usize],
            pool.pos_f64[vids[1] as usize],
            pool.pos_f64[vids[2] as usize],
        ];
        let (aabb_min, aabb_max) = padded_aabb(&pos_f64);
        let e1 = [
            pos_f64[1][0] - pos_f64[0][0],
            pos_f64[1][1] - pos_f64[0][1],
            pos_f64[1][2] - pos_f64[0][2],
        ];
        let e2 = [
            pos_f64[2][0] - pos_f64[0][0],
            pos_f64[2][1] - pos_f64[0][1],
            pos_f64[2][2] - pos_f64[0][2],
        ];
        let normal_f64 = [
            e1[1] * e2[2] - e1[2] * e2[1],
            e1[2] * e2[0] - e1[0] * e2[2],
            e1[0] * e2[1] - e1[1] * e2[0],
        ];
        out.push(InputTri {
            operand,
            source_face: mesh.corner_face(corners[0]),
            source_corners: corners,
            verts: vids,
            plane,
            flipped,
            aabb_min,
            aabb_max,
            pos_f64,
            normal_f64,
        });
    }
    Ok(())
}

fn padded_aabb(pts: &[[f64; 3]; 3]) -> ([f64; 3], [f64; 3]) {
    let mut mn = [f64::INFINITY; 3];
    let mut mx = [f64::NEG_INFINITY; 3];
    for p in pts {
        for k in 0..3 {
            mn[k] = mn[k].min(p[k]);
            mx[k] = mx[k].max(p[k]);
        }
    }
    for k in 0..3 {
        let scale = mn[k].abs().max(mx[k].abs()).max(1.0);
        let pad = scale * 1e-12;
        mn[k] -= pad;
        mx[k] += pad;
    }
    (mn, mx)
}

#[inline]
fn aabb_overlaps(a_min: [f64; 3], a_max: [f64; 3], b_min: [f64; 3], b_max: [f64; 3]) -> bool {
    a_min[0] <= b_max[0]
        && a_max[0] >= b_min[0]
        && a_min[1] <= b_max[1]
        && a_max[1] >= b_min[1]
        && a_min[2] <= b_max[2]
        && a_max[2] >= b_min[2]
}

// ============================================================================
// Deterministic BVH over input triangles
// ============================================================================

struct BvhNode {
    min: [f64; 3],
    max: [f64; 3],
    left: usize,
    right: usize,
    start: usize,
    count: usize,
}

struct Bvh {
    nodes: Vec<BvhNode>,
    order: Vec<usize>,
}

impl Bvh {
    fn build(tris: &[InputTri]) -> Self {
        let mut order: Vec<usize> = (0..tris.len()).collect();
        let mut nodes = Vec::new();
        if !order.is_empty() {
            Self::build_node(tris, &mut order, &mut nodes, 0, tris.len());
        }
        Self { nodes, order }
    }

    fn build_node(
        tris: &[InputTri],
        order: &mut [usize],
        nodes: &mut Vec<BvhNode>,
        start: usize,
        end: usize,
    ) -> usize {
        let mut min = [f64::INFINITY; 3];
        let mut max = [f64::NEG_INFINITY; 3];
        for &idx in &order[start..end] {
            let t = &tris[idx];
            for k in 0..3 {
                min[k] = min[k].min(t.aabb_min[k]);
                max[k] = max[k].max(t.aabb_max[k]);
            }
        }
        let node_idx = nodes.len();
        nodes.push(BvhNode {
            min,
            max,
            left: usize::MAX,
            right: usize::MAX,
            start,
            count: end - start,
        });
        if end - start <= 8 {
            return node_idx;
        }
        let ext = [max[0] - min[0], max[1] - min[1], max[2] - min[2]];
        let axis = if ext[0] >= ext[1] && ext[0] >= ext[2] {
            0
        } else if ext[1] >= ext[2] {
            1
        } else {
            2
        };
        let mid = start + (end - start) / 2;
        order[start..end].select_nth_unstable_by(mid - start, |&a, &b| {
            let ca = tris[a].aabb_min[axis] + tris[a].aabb_max[axis];
            let cb = tris[b].aabb_min[axis] + tris[b].aabb_max[axis];
            ca.total_cmp(&cb).then_with(|| a.cmp(&b))
        });
        let left = Self::build_node(tris, order, nodes, start, mid);
        let right = Self::build_node(tris, order, nodes, mid, end);
        nodes[node_idx].left = left;
        nodes[node_idx].right = right;
        nodes[node_idx].count = 0;
        node_idx
    }

    fn query(&self, min: [f64; 3], max: [f64; 3], out: &mut Vec<usize>) {
        if self.nodes.is_empty() {
            return;
        }
        let mut stack = vec![0usize];
        while let Some(idx) = stack.pop() {
            let node = &self.nodes[idx];
            if !aabb_overlaps(node.min, node.max, min, max) {
                continue;
            }
            if node.count > 0 {
                out.extend_from_slice(&self.order[node.start..node.start + node.count]);
            } else {
                stack.push(node.left);
                stack.push(node.right);
            }
        }
    }
}

// ============================================================================
// Arrangement builder
// ============================================================================

/// Builds the full exact plane-grouped triangle arrangement.
pub fn build_arrangement(
    mut pool: VertexPool,
    input_tris: Vec<InputTri>,
    self_union: bool,
) -> Arrangement {
    let bvh = Bvh::build(&input_tris);

    // Group triangles deterministically by canonical plane key.
    let mut plane_groups: BTreeMap<PlaneKey, Vec<usize>> = BTreeMap::new();
    for (idx, tri) in input_tris.iter().enumerate() {
        plane_groups.entry(tri.plane.clone()).or_default().push(idx);
    }

    let mut sub_tris: Vec<SubTri> = Vec::new();
    let mut candidates = Vec::new();

    for (plane, tri_indices) in &plane_groups {
        let axis = plane.projection_axis();
        let flip_2d = plane.normal_sign(axis) < 0;

        // Compute group AABB for broadphase plane intersection query.
        let mut g_min = [f64::INFINITY; 3];
        let mut g_max = [f64::NEG_INFINITY; 3];
        for &ti in tri_indices {
            let t = &input_tris[ti];
            for k in 0..3 {
                g_min[k] = g_min[k].min(t.aabb_min[k]);
                g_max[k] = g_max[k].max(t.aabb_max[k]);
            }
        }

        // Cache 2D projections for original triangles on this plane.
        let mut orig_2d: Vec<[Rat2; 3]> = Vec::with_capacity(tri_indices.len());
        let mut orig_vids: Vec<[u32; 3]> = Vec::with_capacity(tri_indices.len());
        for &ti in tri_indices {
            let t = &input_tris[ti];
            let mut vids = t.verts;
            if t.flipped {
                vids.swap(1, 2);
            }
            let pts = [
                project_3d(&pool.exact[vids[0] as usize], axis, flip_2d),
                project_3d(&pool.exact[vids[1] as usize], axis, flip_2d),
                project_3d(&pool.exact[vids[2] as usize], axis, flip_2d),
            ];
            orig_2d.push(pts);
            orig_vids.push(vids);
        }

        // Collect clipped intersection segments & isolated points from other planes.
        candidates.clear();
        bvh.query(g_min, g_max, &mut candidates);
        candidates.sort_unstable();

        let mut segments: BTreeSet<[u32; 2]> = BTreeSet::new();
        let mut isolated_pts: BTreeSet<u32> = BTreeSet::new();
        let mut has_external_hit = false;

        for &other_idx in &candidates {
            let other = &input_tris[other_idx];
            if &other.plane == plane {
                continue;
            }
            // Check which triangles on this plane overlap `other`.
            let overlapping: Vec<usize> = tri_indices
                .iter()
                .enumerate()
                .filter(|&(_, &ti)| {
                    let t = &input_tris[ti];
                    aabb_overlaps(t.aabb_min, t.aabb_max, other.aabb_min, other.aabb_max)
                })
                .map(|(local_i, _)| local_i)
                .collect();
            if overlapping.is_empty() {
                continue;
            }

            let v0 = &pool.exact[other.verts[0] as usize];
            let v1 = &pool.exact[other.verts[1] as usize];
            let v2 = &pool.exact[other.verts[2] as usize];
            match intersect_tri_plane([v0, v1, v2], plane) {
                TriPlaneHit::None | TriPlaneHit::Coplanar => {}
                TriPlaneHit::Point(p) => {
                    let p2 = project_3d(&p, axis, flip_2d);
                    let mut hit = false;
                    for &local_i in &overlapping {
                        let [a, b, c] = &orig_2d[local_i];
                        if point_in_or_on_triangle_rat(&p2, a, b, c) {
                            hit = true;
                            break;
                        }
                    }
                    if hit {
                        let vid = pool.insert(p);
                        isolated_pts.insert(vid);
                        has_external_hit = true;
                    }
                }
                TriPlaneHit::Segment(p, q) => {
                    let p2 = project_3d(&p, axis, flip_2d);
                    let q2 = project_3d(&q, axis, flip_2d);
                    for &local_i in &overlapping {
                        let [a, b, c] = &orig_2d[local_i];
                        if let Some((r0, r1)) = clip_segment_to_triangle_2d(&p2, &q2, a, b, c) {
                            let id0 = pool.insert_on_plane(plane, axis, flip_2d, &r0);
                            let id1 = pool.insert_on_plane(plane, axis, flip_2d, &r1);
                            if id0 == id1 {
                                isolated_pts.insert(id0);
                            } else {
                                segments.insert([id0.min(id1), id0.max(id1)]);
                            }
                            has_external_hit = true;
                        }
                    }
                }
            }
        }

        // Fast path: no external intersection hits and no coplanar operand overlap.
        let both_operands = tri_indices.iter().any(|&i| input_tris[i].operand == 0)
            && tri_indices.iter().any(|&i| input_tris[i].operand == 1);
        let fast_ok =
            !has_external_hit && !both_operands && (!self_union || !any_coplanar_overlap(&orig_2d));
        if fast_ok {
            for (local_i, &ti) in tri_indices.iter().enumerate() {
                let vids = orig_vids[local_i];
                let t = &input_tris[ti];
                let centroid = triangle_centroid_3d(&pool, vids);
                let (dw_a, dw_b) = delta_w_for(t);
                sub_tris.push(SubTri {
                    plane: plane.clone(),
                    verts: vids,
                    centroid,
                    covering: vec![ti],
                    delta_w_a: dw_a,
                    delta_w_b: dw_b,
                });
            }
            continue;
        }

        // Add all edges of original triangles on this plane.
        for vids in &orig_vids {
            for (i, j) in [(0, 1), (1, 2), (2, 0)] {
                let (u, v) = (vids[i], vids[j]);
                if u != v {
                    segments.insert([u.min(v), u.max(v)]);
                }
            }
        }

        // Run exact 2D PSLG subdivision, cycle extraction, hole bridging, and ear-clipping.
        let raw_tris = arrange_plane_2d(plane, axis, flip_2d, &mut pool, &segments, &isolated_pts);

        // Classify each atomic sub-triangle against the original triangles on this plane.
        for vids in raw_tris {
            let p0 = project_3d(&pool.exact[vids[0] as usize], axis, flip_2d);
            let p1 = project_3d(&pool.exact[vids[1] as usize], axis, flip_2d);
            let p2 = project_3d(&pool.exact[vids[2] as usize], axis, flip_2d);
            let three = BigRat::from_i64(3);
            let c2 = [
                p0[0].add_ref(&p1[0]).add_ref(&p2[0]).div_ref(&three),
                p0[1].add_ref(&p1[1]).add_ref(&p2[1]).div_ref(&three),
            ];
            let mut covering = Vec::new();
            let mut delta_w_a = 0i64;
            let mut delta_w_b = 0i64;
            for (local_i, &ti) in tri_indices.iter().enumerate() {
                let [a, b, c] = &orig_2d[local_i];
                if point_strictly_in_triangle_rat(&c2, a, b, c) {
                    covering.push(ti);
                    let (da, db) = delta_w_for(&input_tris[ti]);
                    delta_w_a += da;
                    delta_w_b += db;
                }
            }
            if covering.is_empty() {
                continue;
            }
            let centroid = triangle_centroid_3d(&pool, vids);
            sub_tris.push(SubTri {
                plane: plane.clone(),
                verts: vids,
                centroid,
                covering,
                delta_w_a,
                delta_w_b,
            });
        }
    }

    Arrangement {
        pool,
        input_tris,
        sub_tris,
    }
}

#[inline]
fn delta_w_for(tri: &InputTri) -> (i64, i64) {
    let w = if tri.flipped { -1 } else { 1 };
    if tri.operand == 0 { (w, 0) } else { (0, w) }
}

fn triangle_centroid_3d(pool: &VertexPool, vids: [u32; 3]) -> Rat3 {
    let p0 = &pool.exact[vids[0] as usize];
    let p1 = &pool.exact[vids[1] as usize];
    let p2 = &pool.exact[vids[2] as usize];
    let three = BigRat::from_i64(3);
    [
        p0[0].add_ref(&p1[0]).add_ref(&p2[0]).div_ref(&three),
        p0[1].add_ref(&p1[1]).add_ref(&p2[1]).div_ref(&three),
        p0[2].add_ref(&p1[2]).add_ref(&p2[2]).div_ref(&three),
    ]
}

fn any_coplanar_overlap(tris: &[[Rat2; 3]]) -> bool {
    if tris.len() <= 1 {
        return false;
    }
    for i in 0..tris.len() {
        for j in (i + 1)..tris.len() {
            let a = &tris[i];
            let b = &tris[j];
            // Quick check: any vertex strictly inside the other or crossing edges.
            for p in b {
                if point_strictly_in_triangle_rat(p, &a[0], &a[1], &a[2]) {
                    return true;
                }
            }
            for p in a {
                if point_strictly_in_triangle_rat(p, &b[0], &b[1], &b[2]) {
                    return true;
                }
            }
            for &(i0, i1) in &[(0, 1), (1, 2), (2, 0)] {
                for &(j0, j1) in &[(0, 1), (1, 2), (2, 0)] {
                    let o1 = orient2d_rat(&a[i0], &a[i1], &b[j0]);
                    let o2 = orient2d_rat(&a[i0], &a[i1], &b[j1]);
                    let o3 = orient2d_rat(&b[j0], &b[j1], &a[i0]);
                    let o4 = orient2d_rat(&b[j0], &b[j1], &a[i1]);
                    if o1 * o2 < 0 && o3 * o4 < 0 {
                        return true;
                    }
                }
            }
            // Identical triangle centroid inside both.
            let three = BigRat::from_i64(3);
            let cb = [
                b[0][0].add_ref(&b[1][0]).add_ref(&b[2][0]).div_ref(&three),
                b[0][1].add_ref(&b[1][1]).add_ref(&b[2][1]).div_ref(&three),
            ];
            if point_strictly_in_triangle_rat(&cb, &a[0], &a[1], &a[2]) {
                return true;
            }
        }
    }
    false
}

// ============================================================================
// Exact 2D PSLG subdivision, half-edge cycles, hole bridging, ear clipping
// ============================================================================

fn arrange_plane_2d(
    plane: &PlaneKey,
    axis: usize,
    flip_2d: bool,
    pool: &mut VertexPool,
    raw_segments: &BTreeSet<[u32; 2]>,
    isolated_pts: &BTreeSet<u32>,
) -> Vec<[u32; 3]> {
    let seg_list: Vec<[u32; 2]> = raw_segments.iter().copied().collect();
    if seg_list.is_empty() {
        return Vec::new();
    }

    // Collect 2D coordinates for all vertices referenced so far.
    let mut pt2_map: BTreeMap<u32, Rat2> = BTreeMap::new();
    let mut pt2_f64: BTreeMap<u32, [f64; 2]> = BTreeMap::new();
    let get_pt = |pool: &VertexPool,
                  pt2_map: &mut BTreeMap<u32, Rat2>,
                  pt2_f64: &mut BTreeMap<u32, [f64; 2]>,
                  vid: u32| {
        if let std::collections::btree_map::Entry::Vacant(e) = pt2_map.entry(vid) {
            let p2 = project_3d(&pool.exact[vid as usize], axis, flip_2d);
            let f2 = [p2[0].to_f64(), p2[1].to_f64()];
            e.insert(p2);
            pt2_f64.insert(vid, f2);
        }
    };

    for &[u, v] in &seg_list {
        get_pt(pool, &mut pt2_map, &mut pt2_f64, u);
        get_pt(pool, &mut pt2_map, &mut pt2_f64, v);
    }
    for &vid in isolated_pts {
        get_pt(pool, &mut pt2_map, &mut pt2_f64, vid);
    }

    // Precompute padded 2D AABBs for segment pairs.
    let seg_aabb: Vec<([f64; 2], [f64; 2])> = seg_list
        .iter()
        .map(|&[u, v]| {
            let pu = pt2_f64[&u];
            let pv = pt2_f64[&v];
            let mut mn = [pu[0].min(pv[0]), pu[1].min(pv[1])];
            let mut mx = [pu[0].max(pv[0]), pu[1].max(pv[1])];
            for k in 0..2 {
                let s = mn[k].abs().max(mx[k].abs()).max(1.0) * 1e-12;
                mn[k] -= s;
                mx[k] += s;
            }
            (mn, mx)
        })
        .collect();

    // Split lists per segment.
    let mut splits: Vec<BTreeSet<u32>> = seg_list
        .iter()
        .map(|&[u, v]| {
            let mut s = BTreeSet::new();
            s.insert(u);
            s.insert(v);
            s
        })
        .collect();

    // Pairwise segment-segment intersections and collinear endpoint splits.
    for i in 0..seg_list.len() {
        let [a, b] = seg_list[i];
        let (ai_min, ai_max) = seg_aabb[i];
        for j in (i + 1)..seg_list.len() {
            let [c, d] = seg_list[j];
            if a == c || a == d || b == c || b == d {
                // Check collinear overlap of segments sharing an endpoint.
                let pa = pt2_map[&a].clone();
                let pb = pt2_map[&b].clone();
                let pc = pt2_map[&c].clone();
                let pd = pt2_map[&d].clone();
                if point_on_segment_rat(&pc, &pa, &pb) {
                    splits[i].insert(c);
                }
                if point_on_segment_rat(&pd, &pa, &pb) {
                    splits[i].insert(d);
                }
                if point_on_segment_rat(&pa, &pc, &pd) {
                    splits[j].insert(a);
                }
                if point_on_segment_rat(&pb, &pc, &pd) {
                    splits[j].insert(b);
                }
                continue;
            }
            let (aj_min, aj_max) = seg_aabb[j];
            if ai_min[0] > aj_max[0]
                || ai_max[0] < aj_min[0]
                || ai_min[1] > aj_max[1]
                || ai_max[1] < aj_min[1]
            {
                continue;
            }
            let pa = pt2_map[&a].clone();
            let pb = pt2_map[&b].clone();
            let pc = pt2_map[&c].clone();
            let pd = pt2_map[&d].clone();
            if let Some(hit) = segment_proper_or_touch_intersect(&pa, &pb, &pc, &pd) {
                let vid = pool.insert_on_plane(plane, axis, flip_2d, &hit);
                if let std::collections::btree_map::Entry::Vacant(e) = pt2_map.entry(vid) {
                    let f2 = [hit[0].to_f64(), hit[1].to_f64()];
                    e.insert(hit);
                    pt2_f64.insert(vid, f2);
                }
                splits[i].insert(vid);
                splits[j].insert(vid);
            } else {
                // Handle collinear overlapping endpoints.
                if point_on_segment_rat(&pc, &pa, &pb) {
                    splits[i].insert(c);
                }
                if point_on_segment_rat(&pd, &pa, &pb) {
                    splits[i].insert(d);
                }
                if point_on_segment_rat(&pa, &pc, &pd) {
                    splits[j].insert(a);
                }
                if point_on_segment_rat(&pb, &pc, &pd) {
                    splits[j].insert(b);
                }
            }
        }
    }

    // Also split any segment containing an isolated point.
    for &pvid in isolated_pts {
        let p2 = &pt2_map[&pvid];
        for (i, &[a, b]) in seg_list.iter().enumerate() {
            if pvid == a || pvid == b {
                continue;
            }
            if point_on_segment_rat(p2, &pt2_map[&a], &pt2_map[&b]) {
                splits[i].insert(pvid);
            }
        }
    }

    // Emit deduplicated atomic undirected edges.
    let mut atomic_edges: BTreeSet<[u32; 2]> = BTreeSet::new();
    for (i, &[a, b]) in seg_list.iter().enumerate() {
        let pa = &pt2_map[&a];
        let pb = &pt2_map[&b];
        let mut pts_on_seg: Vec<(BigRat, u32)> = splits[i]
            .iter()
            .map(|&vid| (segment_param(pa, pb, &pt2_map[&vid]), vid))
            .collect();
        pts_on_seg.sort_by(|x, y| x.0.cmp(&y.0).then_with(|| x.1.cmp(&y.1)));
        for w in pts_on_seg.windows(2) {
            let u = w[0].1;
            let v = w[1].1;
            if u != v {
                atomic_edges.insert([u.min(v), u.max(v)]);
            }
        }
    }

    if atomic_edges.is_empty() {
        return Vec::new();
    }

    // Build half-edges and sort outgoing half-edges CCW around each vertex.
    let mut half_edges: Vec<(u32, u32)> = Vec::with_capacity(atomic_edges.len() * 2);
    let mut outgoing: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    let mut edge_to_he: BTreeMap<(u32, u32), usize> = BTreeMap::new();

    for &[u, v] in &atomic_edges {
        let h0 = half_edges.len();
        half_edges.push((u, v));
        outgoing.entry(u).or_default().push(h0);
        edge_to_he.insert((u, v), h0);

        let h1 = half_edges.len();
        half_edges.push((v, u));
        outgoing.entry(v).or_default().push(h1);
        edge_to_he.insert((v, u), h1);
    }

    for (&v, list) in &mut outgoing {
        let pv = &pt2_map[&v];
        list.sort_by(|&ha, &hb| {
            let wa = half_edges[ha].1;
            let wb = half_edges[hb].1;
            let da = [
                pt2_map[&wa][0].sub_ref(&pv[0]),
                pt2_map[&wa][1].sub_ref(&pv[1]),
            ];
            let db = [
                pt2_map[&wb][0].sub_ref(&pv[0]),
                pt2_map[&wb][1].sub_ref(&pv[1]),
            ];
            cmp_angle_ccw(&da, &db).then_with(|| wa.cmp(&wb))
        });
    }

    // Trace minimal cycles keeping the interior on the left of each half-edge.
    let mut visited = vec![false; half_edges.len()];
    let mut outer_cycles: Vec<(BigRat, Vec<u32>)> = Vec::new();
    let mut hole_cycles: Vec<(BigRat, Vec<u32>)> = Vec::new();

    for start in 0..half_edges.len() {
        if visited[start] {
            continue;
        }
        let mut cycle = Vec::new();
        let mut cur = start;
        loop {
            if visited[cur] {
                break;
            }
            visited[cur] = true;
            let (u, v) = half_edges[cur];
            cycle.push(u);
            let rev = edge_to_he[&(v, u)];
            let list = &outgoing[&v];
            let pos = list
                .iter()
                .position(|&h| h == rev)
                .expect("reverse half-edge present");
            // Next half-edge keeping face on the left is immediately clockwise from `rev`.
            let next_pos = (pos + list.len() - 1) % list.len();
            cur = list[next_pos];
            if cur == start {
                break;
            }
        }
        let cleaned = strip_backtrack_spikes(cycle);
        if cleaned.len() < 3 {
            continue;
        }
        let pts: Vec<Rat2> = cleaned.iter().map(|v| pt2_map[v].clone()).collect();
        let area2 = polygon_area2_rat(&pts);
        match area2.sign() {
            1 => outer_cycles.push((area2, cleaned)),
            -1 => hole_cycles.push((area2, cleaned)),
            _ => {}
        }
    }

    // Assign each hole cycle to its smallest strictly enclosing outer cycle.
    let mut outer_holes: Vec<Vec<Vec<u32>>> = vec![Vec::new(); outer_cycles.len()];
    for (_, hole) in hole_cycles {
        let m_idx = rightmost_vertex(&hole, &pt2_map);
        let m_pt = &pt2_map[&hole[m_idx]];
        let mut best_outer: Option<(usize, &BigRat)> = None;
        for (oi, (area2, outer)) in outer_cycles.iter().enumerate() {
            let outer_pts: Vec<Rat2> = outer.iter().map(|v| pt2_map[v].clone()).collect();
            if point_strictly_in_polygon_rat(m_pt, &outer_pts) {
                match best_outer {
                    None => best_outer = Some((oi, area2)),
                    Some((_, best_area)) if area2 < best_area => {
                        best_outer = Some((oi, area2));
                    }
                    _ => {}
                }
            }
        }
        if let Some((oi, _)) = best_outer {
            outer_holes[oi].push(hole);
        }
    }

    // Bridge holes into each outer face and ear-clip to CCW triangles.
    let mut result_tris: Vec<[u32; 3]> = Vec::new();
    for (oi, (_, outer)) in outer_cycles.into_iter().enumerate() {
        let mut ring = outer;
        let mut holes = std::mem::take(&mut outer_holes[oi]);
        if !holes.is_empty() {
            // Sort holes rightmost-first so bridges never intersect earlier bridges.
            holes.sort_by(|a, b| {
                let ma = &pt2_map[&a[rightmost_vertex(a, &pt2_map)]];
                let mb = &pt2_map[&b[rightmost_vertex(b, &pt2_map)]];
                mb[0].cmp(&ma[0]).then_with(|| mb[1].cmp(&ma[1]))
            });
            for hole in holes {
                ring = bridge_hole(ring, hole, &pt2_map);
            }
        }
        ear_clip(ring, &pt2_map, &mut result_tris);
    }

    // Insert any genuinely isolated interior vertices (tangent single-point contacts).
    if !isolated_pts.is_empty() {
        let mut used: BTreeSet<u32> = BTreeSet::new();
        for tri in &result_tris {
            used.insert(tri[0]);
            used.insert(tri[1]);
            used.insert(tri[2]);
        }
        for &vid in isolated_pts {
            if used.contains(&vid) {
                continue;
            }
            let p = &pt2_map[&vid];
            if let Some(ti) = result_tris.iter().position(|t| {
                point_strictly_in_triangle_rat(p, &pt2_map[&t[0]], &pt2_map[&t[1]], &pt2_map[&t[2]])
            }) {
                let [a, b, c] = result_tris.swap_remove(ti);
                result_tris.push([a, b, vid]);
                result_tris.push([b, c, vid]);
                result_tris.push([c, a, vid]);
                used.insert(vid);
            }
        }
    }

    result_tris
}

fn half_plane(d: &Rat2) -> u8 {
    let ys = d[1].sign();
    if ys > 0 || (ys == 0 && d[0].sign() > 0) {
        0
    } else {
        1
    }
}

fn cmp_angle_ccw(a: &Rat2, b: &Rat2) -> Ordering {
    half_plane(a).cmp(&half_plane(b)).then_with(|| {
        // cross(a, b) > 0 means a is CW of b, so a < b in CCW order.
        let c = a[0].mul_ref(&b[1]).sub_ref(&a[1].mul_ref(&b[0]));
        0i8.cmp(&c.sign())
    })
}

/// Removes backtracking antenna sequences `[..., u, v, u, ...]` from a cycle.
fn strip_backtrack_spikes(mut cycle: Vec<u32>) -> Vec<u32> {
    let mut changed = true;
    while changed && cycle.len() >= 3 {
        changed = false;
        let n = cycle.len();
        for i in 0..n {
            let prev = (i + n - 1) % n;
            let next = (i + 1) % n;
            if cycle[prev] == cycle[next] {
                if i < next {
                    cycle.remove(next);
                    cycle.remove(i);
                } else {
                    cycle.remove(i);
                    cycle.remove(next);
                }
                changed = true;
                break;
            }
        }
    }
    cycle
}

fn rightmost_vertex(cycle: &[u32], pt2: &BTreeMap<u32, Rat2>) -> usize {
    let mut best = 0;
    for i in 1..cycle.len() {
        let p = &pt2[&cycle[i]];
        let bp = &pt2[&cycle[best]];
        if p[0] > bp[0] || (p[0] == bp[0] && p[1] > bp[1]) {
            best = i;
        }
    }
    best
}

/// True if vector `dir` lies strictly inside or along the CCW interior wedge `(prev -> curr -> next)`.
fn in_corner_wedge(prev: &Rat2, curr: &Rat2, next: &Rat2, target: &Rat2) -> bool {
    let turn = orient2d_rat(prev, curr, next);
    let o_prev = orient2d_rat(prev, curr, target);
    let o_next = orient2d_rat(curr, next, target);
    if turn >= 0 {
        // Convex or straight corner: target must be on the left of both edges.
        o_prev >= 0 && o_next >= 0
    } else {
        // Reflex corner: target can be on the left of either edge.
        o_prev >= 0 || o_next >= 0
    }
}

/// Splices a clockwise `hole` cycle into a CCW `outer` cycle via Eberly's exact ray bridge.
fn bridge_hole(outer: Vec<u32>, hole: Vec<u32>, pt2: &BTreeMap<u32, Rat2>) -> Vec<u32> {
    let m_idx = rightmost_vertex(&hole, pt2);
    let m_vid = hole[m_idx];
    let m = &pt2[&m_vid];

    // Cast +U ray from `m` to edges of `outer`.
    let n = outer.len();
    let mut best_u: Option<BigRat> = None;
    let mut best_edge = 0usize;
    let mut exact_hit_vertex: Option<usize> = None;

    for i in 0..n {
        let a = &pt2[&outer[i]];
        let b = &pt2[&outer[(i + 1) % n]];
        // Edge crosses horizontal line y = m.y (or lies on it to the right of m).
        let ay = a[1].cmp(&m[1]);
        let by = b[1].cmp(&m[1]);
        if ay == Ordering::Equal && a[0] >= m[0] {
            if best_u.as_ref().is_none_or(|bu| a[0] < *bu) {
                best_u = Some(a[0].clone());
                exact_hit_vertex = Some(i);
            }
            continue;
        }
        if by == Ordering::Equal && b[0] >= m[0] {
            if best_u.as_ref().is_none_or(|bu| b[0] < *bu) {
                best_u = Some(b[0].clone());
                exact_hit_vertex = Some((i + 1) % n);
            }
            continue;
        }
        if ay == by {
            continue;
        }
        // Compute intersection u = a.x + (b.x - a.x) * (m.y - a.y) / (b.y - a.y).
        let t = m[1].sub_ref(&a[1]).div_ref(&b[1].sub_ref(&a[1]));
        let u_hit = a[0].add_ref(&b[0].sub_ref(&a[0]).mul_ref(&t));
        if u_hit < m[0] {
            continue;
        }
        if best_u.as_ref().is_none_or(|bu| u_hit < *bu) {
            best_u = Some(u_hit);
            best_edge = i;
            exact_hit_vertex = None;
        }
    }

    let p_idx = if let Some(vi) = exact_hit_vertex {
        select_corner_for_target(&outer, outer[vi], m, pt2).unwrap_or(vi)
    } else {
        let i_pt = [best_u.expect("outer must enclose hole"), m[1].clone()];
        let a_idx = best_edge;
        let b_idx = (best_edge + 1) % n;
        let cand_idx = if pt2[&outer[a_idx]][0] >= pt2[&outer[b_idx]][0] {
            a_idx
        } else {
            b_idx
        };
        let p_pt = &pt2[&outer[cand_idx]];
        // Build CCW triangle (m, i_pt, p_pt) or (m, p_pt, i_pt).
        let tri_ccw = orient2d_rat(m, &i_pt, p_pt) >= 0;
        let (t0, t1, t2) = if tri_ccw {
            (m, &i_pt, p_pt)
        } else {
            (m, p_pt, &i_pt)
        };
        // Find any reflex vertex inside triangle (t0, t1, t2) minimizing angle from +U.
        let mut chosen = cand_idx;
        let mut best_slope_key: Option<(BigRat, BigRat)> = None;
        for ri in 0..n {
            if ri == cand_idx {
                continue;
            }
            let r_vid = outer[ri];
            if r_vid == outer[cand_idx] || r_vid == m_vid {
                continue;
            }
            let prev = &pt2[&outer[(ri + n - 1) % n]];
            let r = &pt2[&r_vid];
            let next = &pt2[&outer[(ri + 1) % n]];
            if orient2d_rat(prev, r, next) >= 0 {
                continue; // not reflex
            }
            if !point_in_or_on_triangle_rat(r, t0, t1, t2) {
                continue;
            }
            let dx = r[0].sub_ref(&m[0]);
            let dy = r[1].sub_ref(&m[1]).abs();
            // Compare tan(theta) = |dy| / dx (if dx == 0, largest).
            let slope = if dx.sign() > 0 {
                dy.div_ref(&dx)
            } else {
                continue;
            };
            let dist2 = dx.mul_ref(&dx).add_ref(&dy.mul_ref(&dy));
            let key = (slope, dist2);
            if best_slope_key.as_ref().is_none_or(|bk| key < *bk) {
                best_slope_key = Some(key);
                chosen = ri;
            }
        }
        select_corner_for_target(&outer, outer[chosen], m, pt2).unwrap_or(chosen)
    };

    // Splice: outer[..=p_idx] + hole[m_idx..] + hole[..m_idx] + [hole[m_idx], outer[p_idx]] + outer[p_idx+1..]
    let mut merged = Vec::with_capacity(outer.len() + hole.len() + 2);
    merged.extend_from_slice(&outer[..=p_idx]);
    for k in 0..hole.len() {
        merged.push(hole[(m_idx + k) % hole.len()]);
    }
    merged.push(m_vid);
    merged.push(outer[p_idx]);
    merged.extend_from_slice(&outer[p_idx + 1..]);
    merged
}

/// If `vid` appears multiple times in `outer` (from prior bridge splices), picks the corner
/// occurrence whose interior angular wedge contains `target`.
fn select_corner_for_target(
    outer: &[u32],
    vid: u32,
    target: &Rat2,
    pt2: &BTreeMap<u32, Rat2>,
) -> Option<usize> {
    let n = outer.len();
    for i in 0..n {
        if outer[i] != vid {
            continue;
        }
        let prev = &pt2[&outer[(i + n - 1) % n]];
        let curr = &pt2[&vid];
        let next = &pt2[&outer[(i + 1) % n]];
        if in_corner_wedge(prev, curr, next, target) {
            return Some(i);
        }
    }
    None
}

/// Exact ear-clipping triangulation of a (weakly) simple CCW polygon cycle.
fn ear_clip(mut ring: Vec<u32>, pt2: &BTreeMap<u32, Rat2>, out: &mut Vec<[u32; 3]>) {
    while ring.len() >= 3 {
        let n = ring.len();
        if n == 3 {
            let [a, b, c] = [ring[0], ring[1], ring[2]];
            if orient2d_rat(&pt2[&a], &pt2[&b], &pt2[&c]) > 0 {
                out.push([a, b, c]);
            }
            break;
        }

        let mut clipped = false;
        for i in 0..n {
            let pi = (i + n - 1) % n;
            let ni = (i + 1) % n;
            let (a_id, b_id, c_id) = (ring[pi], ring[i], ring[ni]);
            if a_id == b_id || b_id == c_id || c_id == a_id {
                ring.remove(i);
                clipped = true;
                break;
            }
            let a = &pt2[&a_id];
            let b = &pt2[&b_id];
            let c = &pt2[&c_id];
            if orient2d_rat(a, b, c) <= 0 {
                continue;
            }
            let mut blocked = false;
            for (k, &vid) in ring.iter().enumerate() {
                if k == pi || k == i || k == ni {
                    continue;
                }
                if vid == a_id || vid == b_id || vid == c_id {
                    continue;
                }
                let p = &pt2[&vid];
                if point_in_or_on_triangle_rat(p, a, b, c) {
                    blocked = true;
                    break;
                }
            }
            if !blocked {
                out.push([a_id, b_id, c_id]);
                ring.remove(i);
                clipped = true;
                break;
            }
        }

        if !clipped {
            // Remove any collinear vertex whose removal preserves positive area (e.g. split edge).
            let mut removed_collinear = false;
            for i in 0..n {
                let pi = (i + n - 1) % n;
                let ni = (i + 1) % n;
                if orient2d_rat(&pt2[&ring[pi]], &pt2[&ring[i]], &pt2[&ring[ni]]) == 0 {
                    ring.remove(i);
                    removed_collinear = true;
                    break;
                }
            }
            if !removed_collinear {
                // Fallback: pick the smallest-area strictly positive ear to guarantee termination.
                let mut best: Option<(BigRat, usize)> = None;
                for i in 0..n {
                    let pi = (i + n - 1) % n;
                    let ni = (i + 1) % n;
                    let area = orient2d_value(&pt2[&ring[pi]], &pt2[&ring[i]], &pt2[&ring[ni]]);
                    if area.sign() > 0 && best.as_ref().is_none_or(|(ba, _)| area < *ba) {
                        best = Some((area, i));
                    }
                }
                if let Some((_, i)) = best {
                    let pi = (i + n - 1) % n;
                    let ni = (i + 1) % n;
                    out.push([ring[pi], ring[i], ring[ni]]);
                    ring.remove(i);
                } else {
                    break;
                }
            }
        }
    }
}
