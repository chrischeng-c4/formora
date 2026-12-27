//! What the renderer, the exporters and measurements read: the scene with its instances
//! expanded and every evaluator applied. See `docs/evaluated-scene.md`.
use crate::error::{Code, Error};
use crate::instances::{self, instanced};
use crate::mesh::MeshHandle;
use crate::operation::{RegistrationError, Registry, Result, scene_invalid};
use crate::scene::{Annotation, EntityKind, Geometry, Material, Scene, SceneError};
use crate::transforms::{relative_matrix, world_matrices_validated};
use glam::{DMat4, DVec3};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, btree_map};
use std::sync::Arc;

/// The most elements that instances make together.
pub const MAX_INSTANCED_ELEMENTS: usize = 100_000;
/// The most instances inside each other.
pub const MAX_INSTANCE_DEPTH: usize = 32;

/// The rows of a matrix that acts on column vectors.
pub type Rows = [[f64; 4]; 4];

pub(crate) fn rows(matrix: DMat4) -> Rows {
    matrix.transpose().to_cols_array_2d()
}

fn matrix(rows: &Rows) -> DMat4 {
    DMat4::from_cols_array_2d(rows).transpose()
}

pub(crate) type Run = fn(&Scene, &mut EvaluatedScene) -> Result<()>;

/// Evaluators run in the order of these, and within one stage in the order of their names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    Modifier,
    Constraint,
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
    pub material_graphs: BTreeMap<String, crate::material_graph::MaterialDef>,
    pub lights: BTreeMap<String, crate::lighting::LightDef>,
    pub environment: Option<crate::lighting::EnvironmentDef>,
    pub environment_image: Option<crate::image::ImageAsset>,
    pub lightmaps: BTreeMap<String, crate::scene::LightmapBinding>,
    pub textures: BTreeMap<String, crate::texture::TextureAsset>,
    pub render_settings: Option<crate::scene::RenderSettings>,
    pub camera_lens: BTreeMap<String, crate::postfx::CameraLens>,
    pub sky: Option<crate::sky::SkyData>,
    /// Effective surface wetness in `[0, 1]` derived from `sky` weather state.
    pub wetness: f64,
    pub active_camera: Option<String>,
    pub annotations: Vec<Annotation>,
    pub volumes: BTreeMap<String, Volume>,
    pub particles: BTreeMap<String, Particles>,
    pub strokes: BTreeMap<String, Stroke>,
}

fn serialize_str<S: serde::Serializer>(
    value: &str,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(value)
}

#[derive(Debug, Clone, Serialize)]
pub struct Element {
    /// The authored entity that this shows.
    pub entity: String,
    #[serde(serialize_with = "serialize_str")]
    pub name: Arc<str>,
    /// The element that this one is placed in.
    pub parent: Option<String>,
    pub local: Rows,
    pub world: Rows,
    pub previous_world: Option<Rows>,
    pub visible: bool,
    pub content: EntityKind,
}

impl Element {
    /// The matrix of `local`.
    pub fn local_matrix(&self) -> DMat4 {
        matrix(&self.local)
    }

    /// The matrix of `world`.
    pub fn world_matrix(&self) -> DMat4 {
        matrix(&self.world)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct EvaluatedMesh {
    pub mesh: MeshHandle,
    /// By vertex ID, in metres.
    pub previous_positions: Option<BTreeMap<String, [f64; 3]>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvaluatedVolumeData {
    pub dims: [u32; 3],
    pub voxel_size: f64,
    pub origin: [f64; 3],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub density: Option<Vec<f32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<Vec<f32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flame: Option<Vec<f32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_density: Option<Vec<f32>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Volume {
    pub world: Rows,
    pub previous_world: Option<Rows>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<EvaluatedVolumeData>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Particles {
    pub positions: Vec<[f64; 3]>,
    pub previous_positions: Option<Vec<[f64; 3]>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub velocities: Option<Vec<[f64; 3]>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radii: Option<Vec<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colors: Option<Vec<[f32; 4]>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_mode: Option<crate::particles::ParticleRenderMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh_asset: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Stroke {
    pub points: Vec<[f64; 3]>,
    pub previous_points: Option<Vec<[f64; 3]>>,
}

impl EvaluatedScene {
    /// The box around the vertices of the element `id` in world space, and of all its copies
    /// if it is an instance: the lowest and the highest corner. `None` without geometry.
    pub fn world_bounds(&self, id: &str) -> Result<Option<[[f64; 3]; 2]>> {
        // `0` follows `/`, so the range holds exactly the copies.
        let copies = self.elements.range(format!("{id}/")..format!("{id}0"));
        let own = self.elements.get(id);
        let mut bounds: Option<(DVec3, DVec3)> = None;
        for (element_id, element) in own
            .into_iter()
            .map(|element| (id, element))
            .chain(copies.map(|(copy_id, copy)| (copy_id.as_str(), copy)))
        {
            let EntityKind::Mesh { geometry, .. } = &element.content else {
                continue;
            };
            let world = element.world_matrix();
            let mut include = |point: &[f64; 3]| -> Result<()> {
                let point = world.transform_point3(DVec3::from_array(*point));
                if !point.is_finite() {
                    let message = format!("transform exceeds runtime range: {element_id}");
                    return Err(scene_invalid(SceneError(message)));
                }
                let (low, high) = bounds.unwrap_or((point, point));
                bounds = Some((low.min(point), high.max(point)));
                Ok(())
            };
            match geometry {
                Geometry::Asset { id } => {
                    let mesh = self.meshes.get(id).ok_or_else(|| {
                        scene_invalid(SceneError(format!("missing mesh asset: {id}")))
                    })?;
                    mesh.mesh
                        .get()?
                        .vertices
                        .values()
                        .try_for_each(&mut include)?;
                }
                primitive => primitive.corners().iter().try_for_each(&mut include)?,
            }
        }
        Ok(bounds.map(|(low, high)| [low.to_array(), high.to_array()]))
    }
}

impl Registry {
    /// A second evaluator with the same stage and name is refused.
    pub fn add_evaluator(
        &mut self,
        evaluator: Evaluator,
    ) -> std::result::Result<(), RegistrationError> {
        match self.evaluators.entry((evaluator.stage, evaluator.name)) {
            btree_map::Entry::Vacant(entry) => {
                entry.insert(evaluator.run);
                Ok(())
            }
            btree_map::Entry::Occupied(_) => {
                Err(RegistrationError::DuplicateName(evaluator.name.into()))
            }
        }
    }

    /// The scene at its time, with every registered evaluator applied.
    pub fn evaluate(&self, scene: &Scene) -> Result<EvaluatedScene> {
        scene.validate().map_err(scene_invalid)?;
        let mut evaluated = expand(scene)?;
        for run in self.evaluators.values() {
            run(scene, &mut evaluated)?;
        }
        Ok(evaluated)
    }
}

/// A valid scene with its instances expanded, before any evaluator.
fn expand(scene: &Scene) -> Result<EvaluatedScene> {
    // Counted before the first copy is made: a small scene can describe billions.
    let unfolded = instances::unfold(scene)
        .map_err(|id| scene_invalid(SceneError(format!("instance cycle: {id}"))))?;
    let copies = scene
        .entities
        .keys()
        .filter_map(|id| instanced(scene, id))
        .fold(0_u64, |sum, collection| {
            sum.saturating_add(unfolded[collection].copies)
        });
    if copies > MAX_INSTANCED_ELEMENTS as u64 {
        let message = format!("the instances make more than {MAX_INSTANCED_ELEMENTS} copies");
        return Err(Error::new(Code::LimitExceeded, "", message)
            .hint("delete instances, or take some out of their collections"));
    }
    let world = world_matrices_validated(scene).map_err(scene_invalid)?;
    let hidden: BTreeSet<&String> = scene
        .collections
        .values()
        .filter(|collection| !collection.visible)
        .flat_map(|collection| &collection.entities)
        .collect();
    let mut elements = BTreeMap::new();
    // The instances whose copies are not made yet.
    let mut open = Vec::new();
    for (id, entity) in &scene.entities {
        let mut visible = !hidden.contains(id);
        let mut content = entity.content.clone();
        if let Some(overrides) = scene
            .asset_links
            .get(id)
            .filter(|link| link.kind == crate::asset_lib::AssetKind::Entity)
            .and_then(|link| link.overrides.as_ref())
        {
            if let Some(v) = overrides.visible {
                visible = visible && v;
            }
            if let Some(mat) = &overrides.material {
                if let EntityKind::Mesh { material, .. } = &mut content {
                    *material = Some(mat.clone());
                }
            }
        }
        if let EntityKind::Instance { collection } = &entity.content {
            open.push((id.clone(), collection, world[id], visible));
        }
        let element = Element {
            entity: id.clone(),
            name: Arc::from(entity.name.as_str()),
            parent: entity.parent.clone(),
            local: rows(relative_matrix(scene, id).map_err(scene_invalid)?),
            world: rows(world[id]),
            previous_world: None,
            visible,
            content,
        };
        elements.insert(id.clone(), element);
    }
    while let Some((instance, collection, placement, visible)) = open.pop() {
        for member in &scene.collections[collection].entities {
            let id = format!("{instance}/{member}");
            let entity = &scene.entities[member];
            let placed = placement * world[member];
            if !placed.is_finite() {
                let message = format!("transform exceeds runtime range: {id}");
                return Err(scene_invalid(SceneError(message)));
            }
            if let EntityKind::Instance { collection } = &entity.content {
                open.push((id.clone(), collection, placed, visible));
            }
            let element = Element {
                entity: member.clone(),
                name: Arc::clone(&elements[member].name),
                parent: Some(instance.clone()),
                local: rows(world[member]),
                world: rows(placed),
                previous_world: None,
                visible,
                content: entity.content.clone(),
            };
            elements.insert(id, element);
        }
    }
    let meshes = scene.mesh_assets.iter().map(|(id, mesh)| {
        let mesh = EvaluatedMesh {
            mesh: mesh.clone(),
            previous_positions: None,
        };
        (id.clone(), mesh)
    });
    Ok(EvaluatedScene {
        elements,
        meshes: meshes.collect(),
        materials: scene.materials.clone(),
        material_graphs: scene.material_graphs.clone(),
        lights: scene.lights.clone(),
        environment: scene.environment.clone(),
        environment_image: scene
            .environment
            .as_ref()
            .and_then(|e| e.texture.as_deref())
            .and_then(|id| scene.images.get(id))
            .cloned(),
        render_settings: scene.render_settings.clone(),
        camera_lens: scene.camera_lens.clone(),
        sky: scene.sky.clone(),
        wetness: scene
            .sky
            .as_ref()
            .map(|s| s.effective_wetness(s.weather.transition_s))
            .unwrap_or(0.0),
        active_camera: scene.active_camera.clone(),
        annotations: scene.annotations.clone(),
        lightmaps: scene.lightmaps.clone(),
        textures: scene
            .lightmaps
            .values()
            .filter_map(|b| {
                scene
                    .textures
                    .get(&b.texture)
                    .map(|t| (b.texture.clone(), t.clone()))
            })
            .collect(),
        volumes: BTreeMap::new(),
        particles: BTreeMap::new(),
        strokes: BTreeMap::new(),
    })
}
