//! A validated scene with atomic updates and a stamp for each value.
use crate::mesh::MeshAsset;
use crate::scene::{Annotation, Door, Entity, Material, Result, Scene, Transform};
use serde_json::Value;
use std::collections::BTreeMap;

/// The identity of one stored value. Compare stamps; a host cannot make them.
#[derive(Clone, Debug)]
pub struct ValueStamp {}

impl PartialEq for ValueStamp {
    fn eq(&self, _other: &Self) -> bool {
        todo!("stamp equality")
    }
}
impl Eq for ValueStamp {}

/// One atomic change. In a map, `None` removes the entry. Transforms apply after the
/// entity changes. A `None` setting keeps the stored value.
#[derive(Default)]
pub struct SceneUpdate {
    pub entities: BTreeMap<String, Option<Entity>>,
    pub transforms: BTreeMap<String, Transform>,
    pub mesh_assets: BTreeMap<String, Option<MeshAsset>>,
    pub materials: BTreeMap<String, Option<Material>>,
    pub revision: Option<u64>,
    pub time_seconds: Option<f64>,
    pub doors: Option<BTreeMap<String, Door>>,
    pub active_camera: Option<Option<String>>,
    pub annotations: Option<Vec<Annotation>>,
    pub authoring_context: Option<Option<Value>>,
    pub object_context: Option<Option<Value>>,
}

/// Owns a valid scene and gives no mutable access to it.
pub struct SceneStore {
    scene: Scene,
}

impl SceneStore {
    pub fn new(scene: Scene) -> Result<Self> {
        let _ = scene;
        todo!("validate and own a scene")
    }

    pub fn scene(&self) -> &Scene {
        &self.scene
    }

    pub fn replace_all(&mut self, scene: Scene) -> Result<()> {
        let _ = scene;
        todo!("replace the scene")
    }

    /// Returns false for an empty update.
    pub fn apply(&mut self, update: SceneUpdate) -> Result<bool> {
        let _ = update;
        todo!("apply an update")
    }

    pub fn stamp(&self) -> ValueStamp {
        todo!("store stamp")
    }

    pub fn settings_stamp(&self) -> ValueStamp {
        todo!("settings stamp")
    }

    pub fn entity_stamp(&self, id: &str) -> Option<ValueStamp> {
        let _ = id;
        todo!("entity stamp")
    }

    pub fn mesh_stamp(&self, id: &str) -> Option<ValueStamp> {
        let _ = id;
        todo!("mesh stamp")
    }

    pub fn material_stamp(&self, id: &str) -> Option<ValueStamp> {
        let _ = id;
        todo!("material stamp")
    }
}
