//! A validated scene with atomic updates and a stamp for each value.
use crate::mesh::MeshHandle;
use crate::scene::{
    Annotation, Door, Entity, Material, Result, Scene, SceneError, Transform, fail,
    forget_placement,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

/// The identity of one stored value. Compare stamps; a host cannot make them.
#[derive(Clone, Debug)]
pub struct ValueStamp(Arc<()>);

impl ValueStamp {
    fn new() -> Self {
        Self(Arc::new(()))
    }
}

impl PartialEq for ValueStamp {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for ValueStamp {}

/// One atomic change. In a map, `None` removes the entry. Transforms apply after the
/// entity changes. A `None` setting keeps the stored value.
#[derive(Default)]
pub struct SceneUpdate {
    pub entities: BTreeMap<String, Option<Entity>>,
    pub transforms: BTreeMap<String, Transform>,
    pub mesh_assets: BTreeMap<String, Option<MeshHandle>>,
    pub materials: BTreeMap<String, Option<Material>>,
    pub revision: Option<u64>,
    pub time_seconds: Option<f64>,
    pub doors: Option<BTreeMap<String, Door>>,
    pub active_camera: Option<Option<String>>,
    pub annotations: Option<Vec<Annotation>>,
    pub authoring_context: Option<Option<Value>>,
    pub object_context: Option<Option<Value>>,
}

fn stamps<T>(values: &BTreeMap<String, T>) -> BTreeMap<String, ValueStamp> {
    values
        .keys()
        .map(|id| (id.clone(), ValueStamp::new()))
        .collect()
}

/// Exchanges the changes with the stored values, so that a second call restores them.
/// Values move and are never copied.
fn swap_entries<T>(values: &mut BTreeMap<String, T>, changes: &mut BTreeMap<String, Option<T>>) {
    for (id, change) in changes {
        *change = match change.take() {
            Some(value) => values.insert(id.clone(), value),
            None => values.remove(id),
        };
    }
}

fn swap_setting<T>(value: &mut T, change: &mut Option<T>) {
    if let Some(change) = change {
        std::mem::swap(value, change);
    }
}

fn check_removals<T>(
    kind: &str,
    values: &BTreeMap<String, T>,
    changes: &BTreeMap<String, Option<T>>,
) -> Result<()> {
    match changes
        .iter()
        .find(|(id, change)| change.is_none() && !values.contains_key(*id))
    {
        Some((id, _)) => fail(format!("unknown {kind}: {id}")),
        None => Ok(()),
    }
}

fn refresh<T>(
    stamps: &mut BTreeMap<String, ValueStamp>,
    values: &BTreeMap<String, T>,
    changes: &BTreeMap<String, Option<T>>,
) {
    for id in changes.keys() {
        if values.contains_key(id) {
            stamps.insert(id.clone(), ValueStamp::new());
        } else {
            stamps.remove(id);
        }
    }
}

/// Owns a valid scene and gives no mutable access to it.
pub struct SceneStore {
    scene: Scene,
    entities: BTreeMap<String, ValueStamp>,
    mesh_assets: BTreeMap<String, ValueStamp>,
    materials: BTreeMap<String, ValueStamp>,
    settings: ValueStamp,
    stamp: ValueStamp,
}

impl SceneStore {
    pub fn new(scene: Scene) -> Result<Self> {
        scene.validate()?;
        Ok(Self {
            entities: stamps(&scene.entities),
            mesh_assets: stamps(&scene.mesh_assets),
            materials: stamps(&scene.materials),
            settings: ValueStamp::new(),
            stamp: ValueStamp::new(),
            scene,
        })
    }

    pub fn scene(&self) -> &Scene {
        &self.scene
    }

    pub fn replace_all(&mut self, scene: Scene) -> Result<()> {
        *self = Self::new(scene)?;
        Ok(())
    }

    /// Returns false for an empty update.
    pub fn apply(&mut self, mut update: SceneUpdate) -> Result<bool> {
        check_removals("entity", &self.scene.entities, &update.entities)?;
        check_removals("mesh asset", &self.scene.mesh_assets, &update.mesh_assets)?;
        check_removals("material", &self.scene.materials, &update.materials)?;
        for (id, transform) in std::mem::take(&mut update.transforms) {
            let stored = &self.scene.entities;
            update
                .entities
                .entry(id.clone())
                .or_insert_with(|| stored.get(&id).cloned())
                .as_mut()
                .ok_or_else(|| SceneError(format!("unknown entity: {id}")))?
                .transform = transform;
        }
        let mut settings_changed = update.revision.is_some()
            || update.time_seconds.is_some()
            || update.doors.is_some()
            || update.active_camera.is_some()
            || update.annotations.is_some()
            || update.authoring_context.is_some()
            || update.object_context.is_some();
        if update.entities.is_empty()
            && update.mesh_assets.is_empty()
            && update.materials.is_empty()
            && !settings_changed
        {
            return Ok(false);
        }
        self.swap(&mut update);
        let removed: Vec<_> = update
            .entities
            .keys()
            .filter(|id| !self.scene.entities.contains_key(*id))
            .collect();
        let context = (!removed.is_empty()).then(|| self.scene.object_context.clone());
        let collections = (!removed.is_empty() && !self.scene.collections.is_empty())
            .then(|| self.scene.collections.clone());
        for id in removed {
            forget_placement(&mut self.scene.object_context, id);
            for collection in self.scene.collections.values_mut() {
                collection.entities.remove(id);
            }
        }
        settings_changed |= context
            .as_ref()
            .is_some_and(|old| *old != self.scene.object_context)
            || collections
                .as_ref()
                .is_some_and(|old| *old != self.scene.collections);
        if let Err(error) = self.scene.validate() {
            if let Some(context) = context {
                self.scene.object_context = context;
            }
            if let Some(collections) = collections {
                self.scene.collections = collections;
            }
            self.swap(&mut update);
            return Err(error);
        }
        refresh(&mut self.entities, &self.scene.entities, &update.entities);
        refresh(
            &mut self.mesh_assets,
            &self.scene.mesh_assets,
            &update.mesh_assets,
        );
        refresh(
            &mut self.materials,
            &self.scene.materials,
            &update.materials,
        );
        if settings_changed {
            self.settings = ValueStamp::new();
        }
        self.stamp = ValueStamp::new();
        Ok(true)
    }

    fn swap(&mut self, update: &mut SceneUpdate) {
        let scene = &mut self.scene;
        swap_entries(&mut scene.entities, &mut update.entities);
        swap_entries(&mut scene.mesh_assets, &mut update.mesh_assets);
        swap_entries(&mut scene.materials, &mut update.materials);
        swap_setting(&mut scene.revision, &mut update.revision);
        swap_setting(&mut scene.time_seconds, &mut update.time_seconds);
        swap_setting(&mut scene.doors, &mut update.doors);
        swap_setting(&mut scene.active_camera, &mut update.active_camera);
        swap_setting(&mut scene.annotations, &mut update.annotations);
        swap_setting(&mut scene.authoring_context, &mut update.authoring_context);
        swap_setting(&mut scene.object_context, &mut update.object_context);
    }

    pub fn stamp(&self) -> ValueStamp {
        self.stamp.clone()
    }

    /// Covers every field that is not a map of entities, meshes or materials.
    pub fn settings_stamp(&self) -> ValueStamp {
        self.settings.clone()
    }

    pub fn entity_stamp(&self, id: &str) -> Option<ValueStamp> {
        self.entities.get(id).cloned()
    }

    pub fn mesh_stamp(&self, id: &str) -> Option<ValueStamp> {
        self.mesh_assets.get(id).cloned()
    }

    pub fn material_stamp(&self, id: &str) -> Option<ValueStamp> {
        self.materials.get(id).cloned()
    }
}
