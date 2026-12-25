//! The plain data from which a world is built. Units: metres, kilograms, seconds, radians.
use serde::{Deserialize, Serialize};

/// Dynamic and kinematic bodies of a world.
pub const MAX_BODIES: usize = 10_000;
pub const MAX_STATIC_BODIES: usize = 100_000;
/// Colliders of one body.
pub const MAX_COLLIDERS: usize = 64;
/// Colliders of all bodies of a world.
pub const MAX_WORLD_COLLIDERS: usize = 1 << 18;
/// Pairs of colliders that touch or nearly touch. Each takes some kilobytes.
pub const MAX_PAIRS: usize = 200_000;
/// Vertices, and also triangles, of one trimesh.
pub const MAX_TRIANGLES: usize = 1_000_000;
pub const MAX_HULL_POINTS: usize = 4_096;
pub const MAX_JOINTS: usize = 10_000;
pub const MAX_FIELDS: usize = 64;
/// Bytes of one ID.
pub const MAX_ID: usize = 128;
pub const MAX_SUBSTEPS: u32 = 32;
pub const MAX_SNAPSHOT_BYTES: usize = 256 << 20;
/// The largest magnitude of any number of the input.
pub const MAX_VALUE: f64 = 1e9;
/// The smallest size, mass, density and period. Far smaller values overflow the solver.
pub const MIN_POSITIVE: f64 = 1e-6;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub gravity: [f64; 3],
    pub step_seconds: f64,
    pub substeps: u32,
    pub seed: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            gravity: [0.0, 0.0, -9.81],
            step_seconds: 1.0 / 60.0,
            substeps: 1,
            seed: 0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct WorldDesc {
    pub settings: Settings,
    pub bodies: Vec<Body>,
    pub joints: Vec<Joint>,
    pub fields: Vec<Field>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BodyKind {
    Static,
    Dynamic,
    Kinematic,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Body {
    pub id: String,
    pub kind: BodyKind,
    pub position: [f64; 3],
    /// Unit quaternion `[x, y, z, w]`.
    pub rotation: [f64; 4],
    pub linear_velocity: [f64; 3],
    pub angular_velocity: [f64; 3],
    /// Replaces the mass that the densities of the colliders give.
    pub mass: Option<f64>,
    pub ccd: bool,
    pub can_sleep: bool,
    pub asleep: bool,
    pub enabled: bool,
    pub colliders: Vec<Collider>,
}

impl Body {
    /// A body at the origin, without colliders.
    pub fn new(id: impl Into<String>, kind: BodyKind) -> Self {
        Self {
            id: id.into(),
            kind,
            position: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            linear_velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            mass: None,
            ccd: false,
            can_sleep: true,
            asleep: false,
            enabled: true,
            colliders: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Collider {
    pub shape: Shape,
    /// Pose in the body.
    pub position: [f64; 3],
    pub rotation: [f64; 4],
    pub friction: f64,
    pub restitution: f64,
    /// kg/m^3.
    pub density: f64,
    pub layers: u32,
    pub mask: u32,
    pub sensor: bool,
}

impl Collider {
    pub fn new(shape: Shape) -> Self {
        Self {
            shape,
            position: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            friction: 0.5,
            restitution: 0.0,
            density: 1000.0,
            layers: 1,
            mask: u32::MAX,
            sensor: false,
        }
    }
}

/// Capsules and cylinders are along Z.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Sphere {
        radius: f64,
    },
    Box {
        half_extents: [f64; 3],
    },
    Capsule {
        radius: f64,
        half_height: f64,
    },
    Cylinder {
        radius: f64,
        half_height: f64,
    },
    ConvexHull {
        points: Vec<[f64; 3]>,
    },
    Trimesh {
        vertices: Vec<[f64; 3]>,
        triangles: Vec<[u32; 3]>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Joint {
    pub id: String,
    pub a: String,
    pub b: String,
    /// World point when the joint is added. The position of `b` if absent.
    pub anchor: Option<[f64; 3]>,
    pub kind: JointKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum JointKind {
    Fixed,
    Point,
    Hinge {
        axis: [f64; 3],
        /// Radians, `[min, max]`.
        limits: Option<[f64; 2]>,
    },
    Slider {
        axis: [f64; 3],
        /// Metres, `[min, max]`.
        limits: Option<[f64; 2]>,
    },
    Spring {
        /// World point on `a`. The position of `a` if absent.
        anchor_a: Option<[f64; 3]>,
        rest_length: f64,
        /// N/m.
        stiffness: f64,
        /// N·s/m.
        damping: f64,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub id: String,
    pub kind: FieldKind,
}

/// Forces in newtons on dynamic bodies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FieldKind {
    Uniform {
        force: [f64; 3],
    },
    Point {
        position: [f64; 3],
        /// Positive pushes away.
        strength: f64,
        radius: Option<f64>,
    },
    Vortex {
        position: [f64; 3],
        axis: [f64; 3],
        strength: f64,
        radius: Option<f64>,
    },
    Turbulence {
        strength: f64,
        size: f64,
        period: f64,
    },
    Drag {
        coefficient: f64,
    },
}
