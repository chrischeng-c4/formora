//! What the renderer, the exporters and measurements read: the scene with its instances
//! expanded and every evaluator applied. See `docs/evaluated-scene.md`.
use crate::mesh::MeshHandle;
use crate::operation::{RegistrationError, Registry, Result};
use crate::scene::{Annotation, EntityKind, Material, Scene};
use serde::Serialize;
use std::collections::BTreeMap;

/// The most elements that instances make together.
pub const MAX_INSTANCED_ELEMENTS: usize = 100_000;
/// The most instances inside each other.
pub const MAX_INSTANCE_DEPTH: usize = 32;

/// The rows of a matrix that acts on column vectors.
pub type Rows = [[f64; 4]; 4];

/// Evaluators run in the order of these, and within one stage in the order of their names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    Modifier,
    ShapeKey,
    Skinning,
    SimulationCache,
    Streaming,
}

#[derive(Debug, Clone, Copy)]
pub struct Evaluator {
    pub stage: Stage,
    pub name: &'static str,
    /// Changes the evaluated scene. The authored scene is only read.
    pub run: fn(&Scene, &mut EvaluatedScene) -> Result<()>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvaluatedScene {
    /// Authored entities by their ID, and the copies of instances by `INSTANCE/ENTITY`.
    pub elements: BTreeMap<String, Element>,
    pub meshes: BTreeMap<String, EvaluatedMesh>,
    pub materials: BTreeMap<String, Material>,
    pub active_camera: Option<String>,
    pub annotations: Vec<Annotation>,
    pub volumes: BTreeMap<String, Volume>,
    pub particles: BTreeMap<String, Particles>,
    pub strokes: BTreeMap<String, Stroke>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Element {
    /// The authored entity that this shows.
    pub entity: String,
    pub name: String,
    /// The element that this one is placed in.
    pub parent: Option<String>,
    pub local: Rows,
    pub world: Rows,
    pub previous_world: Option<Rows>,
    pub visible: bool,
    pub content: EntityKind,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvaluatedMesh {
    pub mesh: MeshHandle,
    /// By vertex ID, in metres.
    pub previous_positions: Option<BTreeMap<String, [f64; 3]>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Volume {
    pub world: Rows,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Particles {
    pub positions: Vec<[f64; 3]>,
    pub previous_positions: Option<Vec<[f64; 3]>>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Stroke {
    pub points: Vec<[f64; 3]>,
    pub previous_points: Option<Vec<[f64; 3]>>,
}

impl Registry {
    /// A second evaluator with the same stage and name is refused.
    pub fn add_evaluator(
        &mut self,
        _evaluator: Evaluator,
    ) -> std::result::Result<(), RegistrationError> {
        todo!("#128: evaluator registration is not implemented")
    }

    /// The scene at its time, with every registered evaluator applied.
    pub fn evaluate(&self, _scene: &Scene) -> Result<EvaluatedScene> {
        todo!("#128: evaluation is not implemented")
    }
}
