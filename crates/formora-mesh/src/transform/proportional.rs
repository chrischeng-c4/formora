//! Proportional editing falloff curves and deterministic distance computation.
use formora_core::mesh::topology::{Mesh, Vertex};
use glam::DVec3;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

/// Falloff curve for proportional editing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Falloff {
    /// Constant weight `1.0` inside the radius.
    Constant,
    /// Linear weight `1 - d / r`.
    Linear,
    /// Smooth cubic Hermite weight `3t^2 - 2t^3`, `t = 1 - d / r`.
    #[default]
    Smooth,
    /// Spherical weight `sqrt(1 - (d / r)^2)`.
    Sphere,
    /// Square-root weight `sqrt(1 - d / r)`.
    Root,
    /// Sharp quadratic weight `(1 - d / r)^2`.
    Sharp,
}

/// Proportional editing configuration for `mesh.transform`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProportionalConfig {
    /// Falloff radius in metres (`> 0`, finite).
    #[schemars(extend("exclusiveMinimum" = 0))]
    pub radius: f64,
    /// Weight curve (default `smooth`).
    #[serde(default)]
    pub falloff: Falloff,
    /// Use geodesic edge-length distance along connected mesh edges instead of Euclidean distance.
    #[serde(default)]
    pub connected: bool,
}

/// Evaluates the proportional editing weight in `[0, 1]` for distance `d` and radius `r`.
pub fn falloff_weight(falloff: Falloff, distance: f64, radius: f64) -> f64 {
    if !(distance.is_finite() && radius.is_finite() && radius > 0.0) {
        return 0.0;
    }
    if distance <= 0.0 {
        return 1.0;
    }
    if distance >= radius {
        return 0.0;
    }
    let ratio = distance / radius;
    let t = 1.0 - ratio;
    match falloff {
        Falloff::Constant => 1.0,
        Falloff::Linear => t,
        Falloff::Smooth => 3.0 * t * t - 2.0 * t * t * t,
        Falloff::Sphere => {
            let v = 1.0 - ratio * ratio;
            if v <= 0.0 { 0.0 } else { libm::sqrt(v) }
        }
        Falloff::Root => {
            if t <= 0.0 {
                0.0
            } else {
                libm::sqrt(t)
            }
        }
        Falloff::Sharp => t * t,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct QueueEntry {
    dist: f64,
    index: usize,
    vertex: Vertex,
}

impl Eq for QueueEntry {}

impl Ord for QueueEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .dist
            .total_cmp(&self.dist)
            .then_with(|| other.index.cmp(&self.index))
    }
}

impl PartialOrd for QueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Computes deterministic per-vertex weights in `[0, 1]` for all vertices affected by
/// proportional editing. Selected vertices always receive weight `1.0`.
pub fn compute_weights(
    mesh: &Mesh,
    selected: &BTreeSet<Vertex>,
    config: ProportionalConfig,
) -> BTreeMap<Vertex, f64> {
    let mut weights = BTreeMap::new();
    if selected.is_empty() {
        return weights;
    }
    for &v in selected {
        weights.insert(v, 1.0);
    }

    if config.connected {
        let mut order_index = BTreeMap::new();
        for (idx, v) in mesh.vertices().enumerate() {
            order_index.insert(v, idx);
        }
        let mut dists: BTreeMap<Vertex, f64> = BTreeMap::new();
        let mut heap = BinaryHeap::new();
        for &v in selected {
            dists.insert(v, 0.0);
            heap.push(QueueEntry {
                dist: 0.0,
                index: order_index[&v],
                vertex: v,
            });
        }
        while let Some(cur) = heap.pop() {
            if let Some(&best) = dists.get(&cur.vertex) {
                if cur.dist > best {
                    continue;
                }
            }
            if cur.dist >= config.radius {
                continue;
            }
            let p_cur = DVec3::from_array(mesh.position(cur.vertex));
            for edge in mesh.vertex_edges(cur.vertex) {
                let [a, b] = mesh.edge_vertices(edge);
                let next = if a == cur.vertex { b } else { a };
                let p_next = DVec3::from_array(mesh.position(next));
                let step = (p_next - p_cur).length();
                let cand = cur.dist + step;
                if cand < config.radius && dists.get(&next).is_none_or(|&prev| cand < prev) {
                    dists.insert(next, cand);
                    heap.push(QueueEntry {
                        dist: cand,
                        index: order_index[&next],
                        vertex: next,
                    });
                }
            }
        }
        for (v, d) in dists {
            if selected.contains(&v) {
                continue;
            }
            let w = falloff_weight(config.falloff, d, config.radius);
            if w > 0.0 {
                weights.insert(v, w);
            }
        }
    } else {
        let seed_positions: Vec<DVec3> = selected
            .iter()
            .map(|&v| DVec3::from_array(mesh.position(v)))
            .collect();
        for v in mesh.vertices() {
            if selected.contains(&v) {
                continue;
            }
            let p = DVec3::from_array(mesh.position(v));
            let mut min_d = f64::INFINITY;
            for &s in &seed_positions {
                let d = (p - s).length();
                if d < min_d {
                    min_d = d;
                }
            }
            if min_d < config.radius {
                let w = falloff_weight(config.falloff, min_d, config.radius);
                if w > 0.0 {
                    weights.insert(v, w);
                }
            }
        }
    }

    weights
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falloff_curves_match_spec() {
        assert_eq!(falloff_weight(Falloff::Linear, 0.0, 2.0), 1.0);
        assert!((falloff_weight(Falloff::Linear, 1.0, 2.0) - 0.5).abs() < 1e-12);
        assert_eq!(falloff_weight(Falloff::Linear, 2.0, 2.0), 0.0);
        assert_eq!(falloff_weight(Falloff::Linear, 3.0, 2.0), 0.0);
        assert_eq!(falloff_weight(Falloff::Constant, 1.9, 2.0), 1.0);
        assert_eq!(falloff_weight(Falloff::Constant, 2.0, 2.0), 0.0);
        // smooth: t=0.5 => 3*0.25 - 2*0.125 = 0.5
        assert!((falloff_weight(Falloff::Smooth, 1.0, 2.0) - 0.5).abs() < 1e-12);
        // sphere: d=1, r=2 => sqrt(0.75)
        assert!((falloff_weight(Falloff::Sphere, 1.0, 2.0) - libm::sqrt(0.75)).abs() < 1e-12);
        // root: t=0.5 => sqrt(0.5)
        assert!((falloff_weight(Falloff::Root, 1.0, 2.0) - libm::sqrt(0.5)).abs() < 1e-12);
        // sharp: t=0.5 => 0.25
        assert!((falloff_weight(Falloff::Sharp, 1.0, 2.0) - 0.25).abs() < 1e-12);
    }
}
