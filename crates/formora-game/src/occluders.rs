//! Static, double-sided triangle blockers with a spatial bounding tree.
use formora_core::scene::{Result, SceneError};
use glam::DVec3;

const SURFACE_EPSILON_METRES: f64 = 0.001;
const LEAF_SIZE: usize = 12;

/// Prepared world-space triangle geometry for repeated segment occlusion queries.
/// Construction validates finite coordinates and skips zero-area triangles.
#[derive(Debug, Default)]
pub struct Occluders {
    root: Option<Box<Node>>,
}

#[derive(Debug)]
struct Face {
    a: DVec3,
    edge1: DVec3,
    edge2: DVec3,
    min: DVec3,
    max: DVec3,
}

#[derive(Debug)]
struct Node {
    min: DVec3,
    max: DVec3,
    contents: Contents,
}

#[derive(Debug)]
enum Contents {
    Leaf(Vec<Face>),
    Branch(Box<Node>, Box<Node>),
}

impl Occluders {
    /// Build the tree once from world-space metre coordinates.
    pub fn from_triangles(triangles: impl IntoIterator<Item = [[f32; 3]; 3]>) -> Result<Self> {
        let mut faces = Vec::new();
        for triangle in triangles {
            let [a, b, c] = triangle.map(|point| DVec3::from_array(point.map(f64::from)));
            if [a, b, c].iter().any(|point| !point.is_finite()) {
                return Err(SceneError("non-finite occluder triangle".into()));
            }
            let edge1 = b - a;
            let edge2 = c - a;
            if edge1.cross(edge2) == DVec3::ZERO {
                continue;
            }
            faces.push(Face {
                a,
                edge1,
                edge2,
                min: a.min(b).min(c),
                max: a.max(b).max(c),
            });
        }
        let root = if faces.is_empty() {
            None
        } else {
            Some(Box::new(Node::build(faces)))
        };
        Ok(Self { root })
    }

    /// Test a finite segment against the tree. Ignore surfaces within one
    /// millimetre of either endpoint to avoid a surface blocking itself.
    /// Invalid and too-short segments return false.
    pub fn blocks(&self, start: [f32; 3], end: [f32; 3]) -> bool {
        let Some(root) = &self.root else { return false };
        let origin = DVec3::from_array(start.map(f64::from));
        let delta = DVec3::from_array(end.map(f64::from)) - origin;
        let length = delta.length();
        if !length.is_finite() || length <= 2.0 * SURFACE_EPSILON_METRES {
            return false;
        }
        let epsilon = SURFACE_EPSILON_METRES / length;
        root.blocks(origin, delta, epsilon)
    }
}

impl Node {
    fn build(mut faces: Vec<Face>) -> Self {
        let min = faces
            .iter()
            .fold(DVec3::splat(f64::INFINITY), |bound, face| {
                bound.min(face.min)
            });
        let max = faces
            .iter()
            .fold(DVec3::splat(f64::NEG_INFINITY), |bound, face| {
                bound.max(face.max)
            });
        let contents = if faces.len() <= LEAF_SIZE {
            Contents::Leaf(faces)
        } else {
            let span = max - min;
            let axis = if span.x >= span.y && span.x >= span.z {
                0
            } else if span.y >= span.z {
                1
            } else {
                2
            };
            let mid = faces.len() / 2;
            // Select the median without sorting the complete partition. This
            // keeps each level linear in the number of faces.
            faces.select_nth_unstable_by(mid, |a, b| {
                (a.min[axis] + a.max[axis]).total_cmp(&(b.min[axis] + b.max[axis]))
            });
            let right = faces.split_off(mid);
            Contents::Branch(Box::new(Self::build(faces)), Box::new(Self::build(right)))
        };
        Self { min, max, contents }
    }

    fn blocks(&self, origin: DVec3, delta: DVec3, epsilon: f64) -> bool {
        if !intersects_bounds(origin, delta, 1.0, self.min, self.max) {
            return false;
        }
        match &self.contents {
            Contents::Leaf(faces) => faces.iter().any(|face| {
                triangle_parameter(origin, delta, face.a, face.edge1, face.edge2)
                    .is_some_and(|t| t > epsilon && t < 1.0 - epsilon)
            }),
            Contents::Branch(left, right) => {
                left.blocks(origin, delta, epsilon) || right.blocks(origin, delta, epsilon)
            }
        }
    }
}

/// Double-sided exact triangle intersection test shared by scene raycasts and occlusion trees.
#[doc(hidden)]
pub fn triangle_parameter(
    origin: DVec3,
    direction: DVec3,
    a: DVec3,
    edge1: DVec3,
    edge2: DVec3,
) -> Option<f64> {
    let p = direction.cross(edge2);
    let determinant = edge1.dot(p);
    if determinant == 0.0 || !determinant.is_finite() {
        return None;
    }
    let offset = origin - a;
    let u = offset.dot(p) / determinant;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let cross = offset.cross(edge1);
    let v = direction.dot(cross) / determinant;
    if !(0.0..=1.0 - u).contains(&v) {
        return None;
    }
    let parameter = edge2.dot(cross) / determinant;
    parameter.is_finite().then_some(parameter)
}

/// Axis-aligned bounding box slab intersection test shared by scene raycasts and occlusion trees.
#[doc(hidden)]
pub fn intersects_bounds(
    origin: DVec3,
    direction: DVec3,
    range: f64,
    min: DVec3,
    max: DVec3,
) -> bool {
    let mut near: f64 = 0.0;
    let mut far = range;
    for axis in 0..3 {
        if direction[axis] == 0.0 {
            if origin[axis] < min[axis] || origin[axis] > max[axis] {
                return false;
            }
        } else {
            let a = (min[axis] - origin[axis]) / direction[axis];
            let b = (max[axis] - origin[axis]) / direction[axis];
            near = near.max(a.min(b));
            far = far.min(a.max(b));
            if near > far {
                return false;
            }
        }
    }
    true
}
