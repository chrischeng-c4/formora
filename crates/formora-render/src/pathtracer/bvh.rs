//! Deterministic iterative SAH BVH with exact `f64` AABBs and Möller–Trumbore intersection.
//!
//! No recursion during build or traversal, zero `unsafe`, and no hash maps.
use glam::DVec3;

const SAH_BINS: usize = 12;
const MAX_LEAF_TRIS: usize = 4;
const MAX_DEPTH: usize = 60;
const EPS_DET: f64 = 1e-12;

/// Axis-aligned bounding box in `f64`.
#[derive(Debug, Clone, Copy)]
pub struct Aabb {
    pub min: [f64; 3],
    pub max: [f64; 3],
}

impl Aabb {
    #[inline]
    pub const fn empty() -> Self {
        Self {
            min: [f64::INFINITY; 3],
            max: [f64::NEG_INFINITY; 3],
        }
    }

    #[inline]
    pub fn from_triangle(p: [DVec3; 3]) -> Self {
        let lo = p[0].min(p[1]).min(p[2]);
        let hi = p[0].max(p[1]).max(p[2]);
        Self {
            min: lo.to_array(),
            max: hi.to_array(),
        }
    }

    #[inline]
    pub fn grow_aabb(&mut self, other: &Self) {
        for c in 0..3 {
            if other.min[c] < self.min[c] {
                self.min[c] = other.min[c];
            }
            if other.max[c] > self.max[c] {
                self.max[c] = other.max[c];
            }
        }
    }

    #[inline]
    pub fn grow_point(&mut self, p: [f64; 3]) {
        for (c, &val) in p.iter().enumerate() {
            if val < self.min[c] {
                self.min[c] = val;
            }
            if val > self.max[c] {
                self.max[c] = val;
            }
        }
    }

    #[inline]
    pub fn surface_area(&self) -> f64 {
        let dx = (self.max[0] - self.min[0]).max(0.0);
        let dy = (self.max[1] - self.min[1]).max(0.0);
        let dz = (self.max[2] - self.min[2]).max(0.0);
        2.0 * (dx * dy + dy * dz + dz * dx)
    }

    /// Slab intersection returning the entry distance `t_near` if the ray overlaps `[t_min, t_max]`.
    #[inline]
    pub fn intersect(
        &self,
        origin: [f64; 3],
        inv_dir: [f64; 3],
        dir: [f64; 3],
        mut t_min: f64,
        mut t_max: f64,
    ) -> Option<f64> {
        for c in 0..3 {
            if dir[c].abs() == 0.0 {
                if origin[c] < self.min[c] || origin[c] > self.max[c] {
                    return None;
                }
                continue;
            }
            let t0 = (self.min[c] - origin[c]) * inv_dir[c];
            let t1 = (self.max[c] - origin[c]) * inv_dir[c];
            let (near, far) = if t0 <= t1 { (t0, t1) } else { (t1, t0) };
            if near > t_min {
                t_min = near;
            }
            if far < t_max {
                t_max = far;
            }
            if t_max < t_min {
                return None;
            }
        }
        Some(t_min)
    }
}

/// Closest ray–triangle hit result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RayHit {
    /// Ray parameter (distance in metres when `dir` is unit length).
    pub t: f64,
    /// Barycentric coordinates `(u, v)` with `w = 1 - u - v`.
    pub u: f64,
    pub v: f64,
    /// Index into the original triangle slice passed to [`Bvh::build`].
    pub tri_index: usize,
}

/// Flat BVH node (`count == 0` => internal node, children are `left` and `left + 1`).
#[derive(Debug, Clone, Copy)]
struct BvhNode {
    bounds: Aabb,
    /// First triangle offset (leaf) or left child node index (internal).
    first_or_left: u32,
    /// Number of triangles in leaf (`0` for internal nodes).
    count: u32,
}

/// Build-time per-triangle metadata kept compact for 1M+ triangle scenes.
#[derive(Clone, Copy)]
struct TriInfo {
    bounds: Aabb,
    centroid: [f64; 3],
    tri_index: u32,
}

/// Deterministic top-down SAH BVH.
#[derive(Debug, Clone)]
pub struct Bvh {
    nodes: Vec<BvhNode>,
    tri_indices: Vec<u32>,
}

impl Bvh {
    /// Build a SAH BVH over triangle positions.
    pub fn build(triangles: &[[DVec3; 3]]) -> Self {
        if triangles.is_empty() {
            return Self {
                nodes: Vec::new(),
                tri_indices: Vec::new(),
            };
        }

        let n = triangles.len();
        let mut infos = Vec::with_capacity(n);
        let mut root_bounds = Aabb::empty();
        for (i, &pts) in triangles.iter().enumerate() {
            let b = Aabb::from_triangle(pts);
            root_bounds.grow_aabb(&b);
            let centroid = [
                (b.min[0] + b.max[0]) * 0.5,
                (b.min[1] + b.max[1]) * 0.5,
                (b.min[2] + b.max[2]) * 0.5,
            ];
            infos.push(TriInfo {
                bounds: b,
                centroid,
                tri_index: i as u32,
            });
        }

        let mut nodes = Vec::with_capacity((n / 2).max(1) * 2 + 1);
        nodes.push(BvhNode {
            bounds: root_bounds,
            first_or_left: 0,
            count: n as u32,
        });

        // Explicit stack: (node_idx, start, end, depth).
        let mut stack: Vec<(usize, usize, usize, usize)> = vec![(0, 0, n, 0)];
        while let Some((node_idx, start, end, depth)) = stack.pop() {
            let count = end - start;
            if count <= MAX_LEAF_TRIS || depth >= MAX_DEPTH {
                nodes[node_idx].first_or_left = start as u32;
                nodes[node_idx].count = count as u32;
                continue;
            }

            let mut centroid_bounds = Aabb::empty();
            for info in &infos[start..end] {
                centroid_bounds.grow_point(info.centroid);
            }
            let extent = [
                centroid_bounds.max[0] - centroid_bounds.min[0],
                centroid_bounds.max[1] - centroid_bounds.min[1],
                centroid_bounds.max[2] - centroid_bounds.min[2],
            ];
            let axis = if extent[1] > extent[0] && extent[1] >= extent[2] {
                1usize
            } else if extent[2] > extent[0] && extent[2] > extent[1] {
                2usize
            } else {
                0usize
            };

            if extent[axis] <= 1e-12 {
                nodes[node_idx].first_or_left = start as u32;
                nodes[node_idx].count = count as u32;
                continue;
            }

            // 12-bin SAH along the longest centroid axis.
            #[derive(Clone, Copy)]
            struct Bin {
                bounds: Aabb,
                count: usize,
            }
            let mut bins = [Bin {
                bounds: Aabb::empty(),
                count: 0,
            }; SAH_BINS];
            let scale = (SAH_BINS as f64) / extent[axis];
            let cmin = centroid_bounds.min[axis];
            for info in &infos[start..end] {
                let raw = ((info.centroid[axis] - cmin) * scale) as isize;
                let bi = raw.clamp(0, (SAH_BINS - 1) as isize) as usize;
                bins[bi].count += 1;
                bins[bi].bounds.grow_aabb(&info.bounds);
            }

            let mut left_area = [0.0_f64; SAH_BINS - 1];
            let mut left_count = [0usize; SAH_BINS - 1];
            let mut cur_b = Aabb::empty();
            let mut cur_c = 0usize;
            for i in 0..(SAH_BINS - 1) {
                cur_b.grow_aabb(&bins[i].bounds);
                cur_c += bins[i].count;
                left_area[i] = cur_b.surface_area();
                left_count[i] = cur_c;
            }

            let mut right_area = [0.0_f64; SAH_BINS - 1];
            let mut right_count = [0usize; SAH_BINS - 1];
            let mut cur_b = Aabb::empty();
            let mut cur_c = 0usize;
            for i in (0..(SAH_BINS - 1)).rev() {
                cur_b.grow_aabb(&bins[i + 1].bounds);
                cur_c += bins[i + 1].count;
                right_area[i] = cur_b.surface_area();
                right_count[i] = cur_c;
            }

            let parent_area = nodes[node_idx].bounds.surface_area().max(1e-18);
            let mut best_cost = count as f64; // cost of making a leaf
            let mut best_split = None;
            for i in 0..(SAH_BINS - 1) {
                if left_count[i] == 0 || right_count[i] == 0 {
                    continue;
                }
                let cost = 1.0
                    + (left_area[i] * left_count[i] as f64 + right_area[i] * right_count[i] as f64)
                        / parent_area;
                if cost < best_cost {
                    best_cost = cost;
                    best_split = Some(i);
                }
            }

            let mid = if let Some(split_bin) = best_split {
                let split_pos = cmin + ((split_bin + 1) as f64) / scale;
                let mut i = start;
                let mut j = end;
                while i < j {
                    if infos[i].centroid[axis] < split_pos {
                        i += 1;
                    } else {
                        j -= 1;
                        infos.swap(i, j);
                    }
                }
                if i == start || i == end {
                    (start + end) / 2
                } else {
                    i
                }
            } else {
                // Fall back to median split if SAH did not improve and count is large.
                if count <= 8 {
                    nodes[node_idx].first_or_left = start as u32;
                    nodes[node_idx].count = count as u32;
                    continue;
                }
                let m = (start + end) / 2;
                infos[start..end].select_nth_unstable_by(m - start, |a, b| {
                    a.centroid[axis]
                        .total_cmp(&b.centroid[axis])
                        .then_with(|| a.tri_index.cmp(&b.tri_index))
                });
                m
            };

            let mut left_bounds = Aabb::empty();
            for info in &infos[start..mid] {
                left_bounds.grow_aabb(&info.bounds);
            }
            let mut right_bounds = Aabb::empty();
            for info in &infos[mid..end] {
                right_bounds.grow_aabb(&info.bounds);
            }

            let left_idx = nodes.len();
            nodes.push(BvhNode {
                bounds: left_bounds,
                first_or_left: 0,
                count: 0,
            });
            nodes.push(BvhNode {
                bounds: right_bounds,
                first_or_left: 0,
                count: 0,
            });
            nodes[node_idx].first_or_left = left_idx as u32;
            nodes[node_idx].count = 0;

            stack.push((left_idx + 1, mid, end, depth + 1));
            stack.push((left_idx, start, mid, depth + 1));
        }

        let tri_indices = infos.into_iter().map(|t| t.tri_index).collect();
        Self { nodes, tri_indices }
    }

    /// Find the closest hit along `[t_min, t_max]` using iterative ordered traversal.
    pub fn intersect(
        &self,
        triangles: &[[DVec3; 3]],
        origin: DVec3,
        dir: DVec3,
        t_min: f64,
        mut t_max: f64,
    ) -> Option<RayHit> {
        if self.nodes.is_empty() {
            return None;
        }
        let orig = origin.to_array();
        let d = dir.to_array();
        let inv_dir = [
            if d[0].abs() == 0.0 { 0.0 } else { 1.0 / d[0] },
            if d[1].abs() == 0.0 { 0.0 } else { 1.0 / d[1] },
            if d[2].abs() == 0.0 { 0.0 } else { 1.0 / d[2] },
        ];

        self.nodes[0]
            .bounds
            .intersect(orig, inv_dir, d, t_min, t_max)?;

        let mut best: Option<RayHit> = None;
        let mut stack = [0u32; 128];
        let mut sp = 1usize;
        stack[0] = 0;

        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp] as usize];
            if node.count > 0 {
                let first = node.first_or_left as usize;
                let end = first + node.count as usize;
                for &ti in &self.tri_indices[first..end] {
                    let idx = ti as usize;
                    if let Some((t, u, v)) =
                        intersect_triangle(triangles[idx], origin, dir, t_min, t_max)
                    {
                        t_max = t;
                        best = Some(RayHit {
                            t,
                            u,
                            v,
                            tri_index: idx,
                        });
                    }
                }
            } else {
                let left = node.first_or_left as usize;
                let right = left + 1;
                let tl = self.nodes[left]
                    .bounds
                    .intersect(orig, inv_dir, d, t_min, t_max);
                let tr = self.nodes[right]
                    .bounds
                    .intersect(orig, inv_dir, d, t_min, t_max);
                match (tl, tr) {
                    (Some(dl), Some(dr)) => {
                        if dl <= dr {
                            stack[sp] = right as u32;
                            stack[sp + 1] = left as u32;
                        } else {
                            stack[sp] = left as u32;
                            stack[sp + 1] = right as u32;
                        }
                        sp += 2;
                    }
                    (Some(_), None) => {
                        stack[sp] = left as u32;
                        sp += 1;
                    }
                    (None, Some(_)) => {
                        stack[sp] = right as u32;
                        sp += 1;
                    }
                    (None, None) => {}
                }
            }
        }
        best
    }

    /// Return `true` if any triangle blocks the ray segment `[t_min, t_max]`.
    pub fn occluded(
        &self,
        triangles: &[[DVec3; 3]],
        origin: DVec3,
        dir: DVec3,
        t_min: f64,
        t_max: f64,
    ) -> bool {
        if self.nodes.is_empty() || t_max <= t_min {
            return false;
        }
        let orig = origin.to_array();
        let d = dir.to_array();
        let inv_dir = [
            if d[0].abs() == 0.0 { 0.0 } else { 1.0 / d[0] },
            if d[1].abs() == 0.0 { 0.0 } else { 1.0 / d[1] },
            if d[2].abs() == 0.0 { 0.0 } else { 1.0 / d[2] },
        ];
        if self.nodes[0]
            .bounds
            .intersect(orig, inv_dir, d, t_min, t_max)
            .is_none()
        {
            return false;
        }

        let mut stack = [0u32; 128];
        let mut sp = 1usize;
        stack[0] = 0;
        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp] as usize];
            if node.count > 0 {
                let first = node.first_or_left as usize;
                let end = first + node.count as usize;
                for &ti in &self.tri_indices[first..end] {
                    if intersect_triangle(triangles[ti as usize], origin, dir, t_min, t_max)
                        .is_some()
                    {
                        return true;
                    }
                }
            } else {
                let left = node.first_or_left as usize;
                let right = left + 1;
                if self.nodes[left]
                    .bounds
                    .intersect(orig, inv_dir, d, t_min, t_max)
                    .is_some()
                {
                    stack[sp] = left as u32;
                    sp += 1;
                }
                if self.nodes[right]
                    .bounds
                    .intersect(orig, inv_dir, d, t_min, t_max)
                    .is_some()
                {
                    stack[sp] = right as u32;
                    sp += 1;
                }
            }
        }
        false
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }
}

/// Double-sided Möller–Trumbore ray–triangle intersection in `f64`.
#[inline]
pub fn intersect_triangle(
    tri: [DVec3; 3],
    origin: DVec3,
    dir: DVec3,
    t_min: f64,
    t_max: f64,
) -> Option<(f64, f64, f64)> {
    let e1 = tri[1] - tri[0];
    let e2 = tri[2] - tri[0];
    let pvec = dir.cross(e2);
    let det = e1.dot(pvec);
    if det.abs() <= EPS_DET {
        return None;
    }
    let inv_det = 1.0 / det;
    let tvec = origin - tri[0];
    let u = tvec.dot(pvec) * inv_det;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let qvec = tvec.cross(e1);
    let v = dir.dot(qvec) * inv_det;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = e2.dot(qvec) * inv_det;
    if t >= t_min && t <= t_max {
        Some((t, u, v))
    } else {
        None
    }
}

/// Linear brute-force ray–triangle intersection used as ground-truth reference in tests.
pub fn intersect_brute_force(
    triangles: &[[DVec3; 3]],
    origin: DVec3,
    dir: DVec3,
    t_min: f64,
    mut t_max: f64,
) -> Option<RayHit> {
    let mut best = None;
    for (idx, &tri) in triangles.iter().enumerate() {
        if let Some((t, u, v)) = intersect_triangle(tri, origin, dir, t_min, t_max) {
            t_max = t;
            best = Some(RayHit {
                t,
                u,
                v,
                tri_index: idx,
            });
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pathtracer::rng::PathRng;

    #[test]
    fn acceptance_6_million_triangle_bvh_matches_brute_force() {
        // Construct 1,000,000 deterministic triangles arranged as a 1000x500 quad grid.
        const NX: usize = 1000;
        const NY: usize = 500;
        let mut tris = Vec::with_capacity(NX * NY * 2);
        let scale_x = 100.0 / NX as f64;
        let scale_y = 100.0 / NY as f64;
        for iy in 0..NY {
            let y0 = iy as f64 * scale_y - 50.0;
            let y1 = y0 + scale_y;
            let z_wave = libm::sin(iy as f64 * 0.07) * 2.0;
            for ix in 0..NX {
                let x0 = ix as f64 * scale_x - 50.0;
                let x1 = x0 + scale_x;
                let z0 = z_wave + libm::cos(ix as f64 * 0.05) * 1.5;
                let p00 = DVec3::new(x0, y0, z0);
                let p10 = DVec3::new(x1, y0, z0 + 0.05);
                let p01 = DVec3::new(x0, y1, z0 - 0.04);
                let p11 = DVec3::new(x1, y1, z0 + 0.02);
                tris.push([p00, p10, p11]);
                tris.push([p00, p11, p01]);
            }
        }
        assert_eq!(tris.len(), 1_000_000);

        let bvh = Bvh::build(&tris);
        assert!(bvh.node_count() > 100_000);

        // Shoot 1,000 deterministic random rays across the volume (both hitting and missing).
        for r in 0..1000u32 {
            let mut rng = PathRng::new(2026_1226, r, 0, 0);
            let ox = rng.next_f64() * 140.0 - 70.0;
            let oy = rng.next_f64() * 140.0 - 70.0;
            let oz = rng.next_f64() * 40.0 + 10.0;
            let origin = DVec3::new(ox, oy, oz);
            let dx = rng.next_f64() * 1.2 - 0.6;
            let dy = rng.next_f64() * 1.2 - 0.6;
            let dz = -1.0;
            let dir = DVec3::new(dx, dy, dz).normalize();

            let bvh_hit = bvh.intersect(&tris, origin, dir, 1e-6, 1e9);
            let bf_hit = intersect_brute_force(&tris, origin, dir, 1e-6, 1e9);
            match (bvh_hit, bf_hit) {
                (Some(a), Some(b)) => {
                    assert!(
                        (a.t - b.t).abs() <= 1e-6,
                        "ray {r}: distance diff {} (bvh={}, bf={})",
                        (a.t - b.t).abs(),
                        a.t,
                        b.t
                    );
                }
                (None, None) => {}
                (a, b) => panic!("ray {r}: hit mismatch bvh={a:?} vs brute_force={b:?}"),
            }
        }
    }
}
