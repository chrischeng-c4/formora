//! Conservative frustum culling for static indexed triangle lists.
use std::ops::Range;

/// Immutable bounds for consecutive batches of triangles. The index buffer
/// stays in its original order and a triangle always belongs to one batch.
#[derive(Debug, Clone)]
pub struct Clusters {
    clusters: Vec<Cluster>,
}

#[derive(Debug, Clone)]
struct Cluster {
    indices: Range<u32>,
    bounds: Option<Bounds>,
}

#[derive(Debug, Clone)]
struct Bounds {
    limits: [[f64; 3]; 2],
    max_abs: [f64; 3],
}

impl Clusters {
    /// Build bounds from an immutable triangle index list and world positions.
    /// Invalid indices, partial triangles, or invalid batch sizes return an
    /// error before invoking `position`. Batches with non-finite or subnormal
    /// positions stay visible. Build new bounds after changing positions or indices.
    pub fn build(
        vertices: usize,
        indices: &[u32],
        triangles_per_batch: usize,
        position: impl Fn(usize) -> [f32; 3],
    ) -> Result<Self, &'static str> {
        let batch_size = triangles_per_batch
            .checked_mul(3)
            .filter(|size| *size > 0)
            .ok_or("invalid triangle batch size")?;
        if indices.len() % 3 != 0 || u32::try_from(indices.len()).is_err() {
            return Err("invalid triangle index count");
        }
        if indices.iter().any(|&index| index as usize >= vertices) {
            return Err("triangle vertex index is out of bounds");
        }
        let mut clusters = Vec::with_capacity(indices.len().div_ceil(batch_size));
        let mut start = 0;
        for batch in indices.chunks(batch_size) {
            let end = start + batch.len() as u32;
            clusters.push(Cluster {
                indices: start..end,
                bounds: Bounds::build(batch.iter().map(|&index| position(index as usize))),
            });
            start = end;
        }
        Ok(Self { clusters })
    }

    pub fn len(&self) -> usize {
        self.clusters.len()
    }

    pub fn is_empty(&self) -> bool {
        self.clusters.is_empty()
    }

    /// Fill `ranges` with conservative visible index ranges in original order.
    /// Adjacent visible batches merge into a single range. Reserve `len()` once
    /// to avoid per-frame allocations. `vp` is a column-major world-to-clip
    /// matrix with homogeneous depth in [0, w]. Supply the actual matrix for
    /// the current pass, including reflections or shadow views if applicable.
    pub fn visible(&self, vp: [[f32; 4]; 4], ranges: &mut Vec<Range<u32>>) {
        ranges.clear();
        let Some(frustum) = Frustum::new(vp) else {
            // Non-finite or subnormal transform inputs cannot provide a
            // safe rejection test.
            if let Some(last) = self.clusters.last() {
                ranges.push(0..last.indices.end);
            }
            return;
        };
        for cluster in &self.clusters {
            if cluster
                .bounds
                .as_ref()
                .is_some_and(|bounds| frustum.outside(bounds))
            {
                continue;
            }
            if let Some(last) = ranges
                .last_mut()
                .filter(|last| last.end == cluster.indices.start)
            {
                last.end = cluster.indices.end;
            } else {
                ranges.push(cluster.indices.clone());
            }
        }
    }
}

impl Bounds {
    fn build(positions: impl Iterator<Item = [f32; 3]>) -> Option<Self> {
        let mut min = [f64::INFINITY; 3];
        let mut max = [f64::NEG_INFINITY; 3];
        for position in positions {
            if !position.iter().all(|v| v.is_finite() && !v.is_subnormal()) {
                return None;
            }
            for axis in 0..3 {
                let value = f64::from(position[axis]);
                min[axis] = min[axis].min(value);
                max[axis] = max[axis].max(value);
            }
        }
        let max_abs = std::array::from_fn(|axis| min[axis].abs().max(max[axis].abs()));
        Some(Self {
            limits: [min, max],
            max_abs,
        })
    }
}

struct Plane {
    coefficients: [f64; 4],
    upper: [usize; 3],
}

impl Plane {
    fn new(coefficients: [f64; 4]) -> Self {
        let upper = std::array::from_fn(|axis| usize::from(coefficients[axis] >= 0.0));
        Self {
            coefficients,
            upper,
        }
    }

    fn maximum(&self, bounds: &Bounds) -> f64 {
        let [x, y, z, w] = self.coefficients;
        let [ix, iy, iz] = self.upper;
        x * bounds.limits[ix][0] + y * bounds.limits[iy][1] + z * bounds.limits[iz][2] + w
    }
}

struct Frustum {
    planes: [Plane; 6],
    matrix_abs: [f64; 4],
}

impl Frustum {
    fn new(vp: [[f32; 4]; 4]) -> Option<Self> {
        if !vp
            .iter()
            .flatten()
            .all(|v| v.is_finite() && !v.is_subnormal())
        {
            return None;
        }
        let [x, y, z, w]: [[f64; 4]; 4] =
            std::array::from_fn(|row| vp.map(|column| f64::from(column[row])));
        let combine = |row: [f64; 4], sign: f64| std::array::from_fn(|i| w[i] + row[i] * sign);
        // The six inclusive homogeneous half-spaces are -w <= x,y <= w
        // and 0 <= z <= w. No perspective divide is needed, even near w=0.
        let planes = [
            combine(x, 1.0),
            combine(x, -1.0),
            combine(y, 1.0),
            combine(y, -1.0),
            z,
            combine(z, -1.0),
        ]
        .map(Plane::new);
        let matrix_abs = vp.map(|column| {
            column
                .into_iter()
                .map(|v| f64::from(v.abs()))
                .fold(0.0, f64::max)
        });
        Some(Self { planes, matrix_abs })
    }

    fn outside(&self, bounds: &Bounds) -> bool {
        let [x, y, z] = bounds.max_abs;
        let [a, b, c, d] = self.matrix_abs;
        let magnitude = x * a + y * b + z * c + d;
        // Bound the size of each clip row calculation, including intermediate
        // terms. Keep possible f32 overflow visible. The roundoff margin covers
        // both rows of a plane (even if their coefficients nearly cancel) and
        // allows subnormal GPU arithmetic to flush to zero.
        if magnitude > f64::from(f32::MAX) * 0.5 {
            return false;
        }
        let tolerance = 16.0 * (magnitude * f64::from(f32::EPSILON) + f64::from(f32::MIN_POSITIVE));
        self.planes
            .iter()
            .any(|plane| plane.maximum(bounds) < -tolerance)
    }
}
