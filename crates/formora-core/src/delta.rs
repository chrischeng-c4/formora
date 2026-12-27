//! Incremental dirty tracking, rollback journal, validation, and patch generation.
//!
//! When an edit uses tracked `Command` mutations, only touched fields and keys are recorded,
//! validated, serialized into `changes` and `history::Step`, and spliced into `project.json`.
use crate::anim::{Action, Driver};
use crate::anim_graph::{AnimGraph, NlaTrack};
use crate::constraints::Constraint;
use crate::curve::Curve;
use crate::game::GameData;
use crate::geom_cache::GeometryCacheDoc;
use crate::image::ImageAsset;
use crate::lod::LodEntry;
use crate::material_graph::MaterialDef;
use crate::mesh::MeshHandle;
use crate::modifier::Modifier;
use crate::motion::{RigData, SkinBinding};
use crate::pcg::{ExclusionShapeDoc, PcgGraphDoc};
use crate::physics::{
    CharacterConfig, PhysicsBody, PhysicsCollider, PhysicsField, PhysicsJoint, RagdollData,
};
use crate::plugin::PluginRecord;
use crate::procedural::{ProceduralBinding, ProceduralGraph};
use crate::project::history::{self, Change, Key};
use crate::retarget::RetargetMap;
use crate::scene::{
    Annotation, Collection, Door, Entity, EntityKind, Geometry, Material, NamedSelection,
    RenderSettings, Result, Scene, SceneError, fail, valid_id,
};
use crate::sculpt::MultiresHierarchy;
use crate::shapekey::MeshShapeKeys;
use crate::terrain::TerrainData;
use crate::water_road::{RoadDoc, WaterBodyDoc};
use crate::world_partition::WorldPartitionDoc;
use crate::{instances, references, transforms};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Tracks which top-level fields and collection keys were touched by an edit step or call.
#[derive(Debug, Default, Clone)]
pub(crate) struct SceneDelta {
    pub entities: BTreeSet<String>,
    pub entities_removed: BTreeSet<String>,
    pub entities_parent_changed: BTreeSet<String>,
    pub materials: BTreeSet<String>,
    pub materials_removed: BTreeSet<String>,
    pub mesh_assets: BTreeSet<String>,
    pub mesh_assets_removed: BTreeSet<String>,
    pub mesh_selections: BTreeSet<String>,
    pub collections: BTreeSet<String>,
    pub collections_removed: BTreeSet<String>,
    pub doors: BTreeSet<String>,
    pub physics_bodies: BTreeSet<String>,
    pub physics_colliders: BTreeSet<String>,
    pub physics_joints: BTreeSet<String>,
    pub physics_fields: BTreeSet<String>,
    pub actions: BTreeSet<String>,
    pub drivers: BTreeSet<String>,
    pub shape_keys: BTreeSet<String>,
    pub images: BTreeSet<String>,
    pub textures: BTreeSet<String>,
    pub lightmaps: BTreeSet<String>,
    pub rigs: BTreeSet<String>,
    pub skin_bindings: BTreeSet<String>,
    pub characters: BTreeSet<String>,
    pub cloth: BTreeSet<String>,
    pub softbodies: BTreeSet<String>,
    pub ragdolls: BTreeSet<String>,
    pub constraints: BTreeSet<String>,
    pub curves: BTreeSet<String>,
    pub modifiers: BTreeSet<String>,
    pub procedural_graphs: BTreeSet<String>,
    pub procedural_bindings: BTreeSet<String>,
    pub material_graphs: BTreeSet<String>,
    pub asset_libraries: BTreeSet<String>,
    pub asset_links: BTreeSet<String>,
    pub asset_tags: BTreeSet<String>,
    pub budgets: BTreeSet<String>,
    pub terrains: BTreeSet<String>,
    pub exclusion_shapes: BTreeSet<String>,
    pub pcg_graphs: BTreeSet<String>,
    pub multires: BTreeSet<String>,
    pub lights: BTreeSet<String>,
    pub camera_lens: BTreeSet<String>,
    pub sequences: BTreeSet<String>,
    pub composite_graphs: BTreeSet<String>,
    pub tracking_clips: BTreeSet<String>,
    pub masks: BTreeSet<String>,
    pub media_clips: BTreeSet<String>,
    pub edits: BTreeSet<String>,
    pub drawings: BTreeSet<String>,
    pub environment: bool,
    pub color_view: bool,
    pub lod_assets: BTreeSet<String>,
    pub nla_tracks: BTreeSet<String>,
    pub anim_graphs: BTreeSet<String>,
    pub retarget_maps: BTreeSet<String>,
    pub gas_domains: BTreeSet<String>,
    pub liquid_domains: BTreeSet<String>,
    pub sky: bool,
    pub waters: BTreeSet<String>,
    pub roads: BTreeSet<String>,
    pub geometry_caches: BTreeSet<String>,
    pub plugins: BTreeSet<String>,
    pub annotations_from: Option<usize>,
    pub time_seconds: bool,
    pub previous_time_seconds: bool,
    pub active_camera: bool,
    pub object_context: bool,
    pub render_settings: bool,
    pub world_partition: bool,
    pub game: bool,
    pub full: bool,
}

impl SceneDelta {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn touch_entity(&mut self, id: &str) {
        self.entities.insert(id.to_owned());
    }

    pub fn touch_entity_parent(&mut self, id: &str) {
        self.entities.insert(id.to_owned());
        self.entities_parent_changed.insert(id.to_owned());
    }

    pub fn remove_entity(&mut self, id: &str) {
        self.entities.insert(id.to_owned());
        self.entities_removed.insert(id.to_owned());
        self.entities_parent_changed.insert(id.to_owned());
    }

    pub fn touch_material(&mut self, id: &str) {
        self.materials.insert(id.to_owned());
    }

    pub fn touch_mesh_asset(&mut self, id: &str) {
        self.mesh_assets.insert(id.to_owned());
    }

    pub fn remove_mesh_asset(&mut self, id: &str) {
        self.mesh_assets.insert(id.to_owned());
        self.mesh_assets_removed.insert(id.to_owned());
    }

    pub fn touch_mesh_selection(&mut self, mesh_id: &str) {
        self.mesh_selections.insert(mesh_id.to_owned());
    }

    pub fn touch_door(&mut self, id: &str) {
        self.doors.insert(id.to_owned());
    }

    pub fn touch_collection(&mut self, id: &str) {
        self.collections.insert(id.to_owned());
    }

    pub fn touch_annotation(&mut self, index: usize) {
        self.annotations_from = Some(self.annotations_from.map_or(index, |prev| prev.min(index)));
    }
}

/// Pre-mutation values for every field/key touched since the start of an edit or batch.
///
/// The first touch of any key records its original value so rollback restores the exact
/// starting state and `build_patch` compares original values directly against the final scene.
#[derive(Debug, Default)]
pub(crate) struct SceneUndo {
    pub entities: BTreeMap<String, Option<Entity>>,
    pub materials: BTreeMap<String, Option<Material>>,
    pub mesh_assets: BTreeMap<String, Option<MeshHandle>>,
    pub mesh_selections: BTreeMap<String, Option<BTreeMap<String, NamedSelection>>>,
    pub collections: BTreeMap<String, Option<Collection>>,
    pub doors: BTreeMap<String, Option<Door>>,
    pub physics_bodies: BTreeMap<String, Option<PhysicsBody>>,
    pub physics_colliders: BTreeMap<String, Option<PhysicsCollider>>,
    pub physics_joints: BTreeMap<String, Option<PhysicsJoint>>,
    pub physics_fields: BTreeMap<String, Option<PhysicsField>>,
    pub actions: BTreeMap<String, Option<Action>>,
    pub drivers: BTreeMap<String, Option<Driver>>,
    pub shape_keys: BTreeMap<String, Option<MeshShapeKeys>>,
    pub images: BTreeMap<String, Option<ImageAsset>>,
    pub textures: BTreeMap<String, Option<crate::texture::TextureAsset>>,
    pub lightmaps: BTreeMap<String, Option<crate::scene::LightmapBinding>>,
    pub rigs: BTreeMap<String, Option<RigData>>,
    pub skin_bindings: BTreeMap<String, Option<SkinBinding>>,
    pub characters: BTreeMap<String, Option<CharacterConfig>>,
    pub cloth: BTreeMap<String, Option<crate::cloth::ClothConfig>>,
    pub softbodies: BTreeMap<String, Option<crate::softbody::SoftBodyConfig>>,
    pub ragdolls: BTreeMap<String, Option<RagdollData>>,
    pub constraints: BTreeMap<String, Option<Constraint>>,
    pub curves: BTreeMap<String, Option<Curve>>,
    pub modifiers: BTreeMap<String, Option<Vec<Modifier>>>,
    pub procedural_graphs: BTreeMap<String, Option<ProceduralGraph>>,
    pub procedural_bindings: BTreeMap<String, Option<ProceduralBinding>>,
    pub material_graphs: BTreeMap<String, Option<MaterialDef>>,
    pub asset_libraries: BTreeMap<String, Option<crate::asset_lib::AssetLibrary>>,
    pub asset_links: BTreeMap<String, Option<crate::asset_lib::AssetLink>>,
    pub asset_tags: BTreeMap<String, Option<BTreeSet<String>>>,
    pub conflicts: BTreeMap<String, Option<crate::merge::MergeConflict>>,
    pub budgets: BTreeMap<String, Option<crate::budget::BudgetSpec>>,
    pub sim_caches: BTreeMap<String, Option<crate::sim_cache::SimCacheManifest>>,
    pub terrains: BTreeMap<String, Option<TerrainData>>,
    pub exclusion_shapes: BTreeMap<String, Option<ExclusionShapeDoc>>,
    pub pcg_graphs: BTreeMap<String, Option<PcgGraphDoc>>,
    pub multires: BTreeMap<String, Option<MultiresHierarchy>>,
    pub lights: BTreeMap<String, Option<crate::lighting::LightDef>>,
    pub camera_lens: BTreeMap<String, Option<crate::postfx::CameraLens>>,
    pub sequences: BTreeMap<String, Option<crate::sequence::SequenceDoc>>,
    pub composite_graphs: BTreeMap<String, Option<crate::composite::CompositeGraphDoc>>,
    pub tracking_clips: BTreeMap<String, Option<crate::tracking_mask::TrackingClipDoc>>,
    pub masks: BTreeMap<String, Option<crate::tracking_mask::SplineMaskDoc>>,
    pub media_clips: BTreeMap<String, Option<crate::edit_timeline::MediaAssetDoc>>,
    pub edits: BTreeMap<String, Option<crate::edit_timeline::EditTimelineDoc>>,
    pub drawings: BTreeMap<String, Option<crate::drawing::DrawingDoc>>,
    pub environment: Option<Option<crate::lighting::EnvironmentDef>>,
    pub color_view: Option<Option<crate::color_mgmt::ColorViewSettings>>,
    pub lod_assets: BTreeMap<String, Option<LodEntry>>,
    pub nla_tracks: BTreeMap<String, Option<Vec<NlaTrack>>>,
    pub anim_graphs: BTreeMap<String, Option<AnimGraph>>,
    pub retarget_maps: BTreeMap<String, Option<RetargetMap>>,
    pub particle_systems: BTreeMap<String, Option<crate::particles::ParticleSystem>>,
    pub fractures: BTreeMap<String, Option<crate::fracture::FractureSet>>,
    pub gas_domains: BTreeMap<String, Option<crate::gas::GasDomain>>,
    pub liquid_domains: BTreeMap<String, Option<crate::liquid::LiquidDomain>>,
    pub sky: Option<Option<crate::sky::SkyData>>,
    pub waters: BTreeMap<String, Option<WaterBodyDoc>>,
    pub roads: BTreeMap<String, Option<RoadDoc>>,
    pub geometry_caches: BTreeMap<String, Option<GeometryCacheDoc>>,
    pub plugins: BTreeMap<String, Option<PluginRecord>>,
    pub annotations_orig_len: Option<usize>,
    pub annotations_saved: BTreeMap<usize, Annotation>,
    pub time_seconds: Option<f64>,
    pub previous_time_seconds: Option<Option<f64>>,
    pub active_camera: Option<Option<String>>,
    pub authoring_context: Option<Option<Value>>,
    pub object_context: Option<Option<Value>>,
    pub render_settings: Option<Option<RenderSettings>>,
    pub world_partition: Option<Option<WorldPartitionDoc>>,
    pub game: Option<GameData>,
    pub was_empty_mesh_assets: Option<bool>,
    pub was_empty_mesh_selections: Option<bool>,
    pub was_empty_collections: Option<bool>,
    pub was_empty_physics_bodies: Option<bool>,
    pub was_empty_physics_colliders: Option<bool>,
    pub was_empty_physics_joints: Option<bool>,
    pub was_empty_physics_fields: Option<bool>,
    pub was_empty_actions: Option<bool>,
    pub was_empty_drivers: Option<bool>,
    pub was_empty_shape_keys: Option<bool>,
    pub was_empty_images: Option<bool>,
    pub was_empty_textures: Option<bool>,
    pub was_empty_lightmaps: Option<bool>,
    pub was_empty_rigs: Option<bool>,
    pub was_empty_skin_bindings: Option<bool>,
    pub was_empty_characters: Option<bool>,
    pub was_empty_cloth: Option<bool>,
    pub was_empty_softbodies: Option<bool>,
    pub was_empty_ragdolls: Option<bool>,
    pub was_empty_constraints: Option<bool>,
    pub was_empty_curves: Option<bool>,
    pub was_empty_modifiers: Option<bool>,
    pub was_empty_procedural_graphs: Option<bool>,
    pub was_empty_procedural_bindings: Option<bool>,
    pub was_empty_material_graphs: Option<bool>,
    pub was_empty_asset_libraries: Option<bool>,
    pub was_empty_asset_links: Option<bool>,
    pub was_empty_asset_tags: Option<bool>,
    pub was_empty_conflicts: Option<bool>,
    pub was_empty_budgets: Option<bool>,
    pub was_empty_sim_caches: Option<bool>,
    pub was_empty_terrains: Option<bool>,
    pub was_empty_exclusion_shapes: Option<bool>,
    pub was_empty_pcg_graphs: Option<bool>,
    pub was_empty_multires: Option<bool>,
    pub was_empty_lights: Option<bool>,
    pub was_empty_camera_lens: Option<bool>,
    pub was_empty_lod_assets: Option<bool>,
    pub was_empty_nla_tracks: Option<bool>,
    pub was_empty_anim_graphs: Option<bool>,
    pub was_empty_retarget_maps: Option<bool>,
    pub was_empty_particle_systems: Option<bool>,
    pub was_empty_fractures: Option<bool>,
    pub was_empty_gas_domains: Option<bool>,
    pub was_empty_liquid_domains: Option<bool>,
    pub was_empty_waters: Option<bool>,
    pub was_empty_roads: Option<bool>,
    pub was_empty_sequences: Option<bool>,
    pub was_empty_composite_graphs: Option<bool>,
    pub was_empty_tracking_clips: Option<bool>,
    pub was_empty_masks: Option<bool>,
    pub was_empty_media_clips: Option<bool>,
    pub was_empty_edits: Option<bool>,
    pub was_empty_drawings: Option<bool>,
    pub was_empty_geometry_caches: Option<bool>,
    pub was_empty_plugins: Option<bool>,
    pub delta: SceneDelta,
    /// Per-step delta used for incremental validation inside `batch.run`.
    pub step_delta: SceneDelta,
    /// Full pre-call snapshot captured lazily only if an edit requests raw `&mut Scene`.
    pub full_backup: Option<Scene>,
}

macro_rules! record_map_key {
    ($undo:expr, $scene:expr, $map:ident, $empty_flag:ident, $id:expr) => {{
        let key: &str = $id;
        if let Some(flag) = Some(&mut $undo.$empty_flag) {
            flag.get_or_insert_with(|| $scene.$map.is_empty());
        }
        if !$undo.$map.contains_key(key) {
            let prev = $scene.$map.get(key).cloned();
            $undo.$map.insert(key.to_owned(), prev);
        }
    }};
}

impl SceneUndo {
    pub fn record_entity(&mut self, scene: &Scene, id: &str, parent_changed: bool) {
        if !self.entities.contains_key(id) {
            self.entities
                .insert(id.to_owned(), scene.entities.get(id).cloned());
        }
        if parent_changed {
            self.delta.touch_entity_parent(id);
            self.step_delta.touch_entity_parent(id);
        } else {
            self.delta.touch_entity(id);
            self.step_delta.touch_entity(id);
        }
    }

    pub fn record_entity_removed(&mut self, scene: &Scene, id: &str) {
        if !self.entities.contains_key(id) {
            self.entities
                .insert(id.to_owned(), scene.entities.get(id).cloned());
        }
        self.delta.remove_entity(id);
        self.step_delta.remove_entity(id);
    }

    pub fn record_material(&mut self, scene: &Scene, id: &str) {
        if !self.materials.contains_key(id) {
            self.materials
                .insert(id.to_owned(), scene.materials.get(id).cloned());
        }
        self.delta.touch_material(id);
        self.step_delta.touch_material(id);
    }

    pub fn record_material_graph(&mut self, scene: &Scene, id: &str) {
        record_map_key!(self, scene, material_graphs, was_empty_material_graphs, id);
        self.delta.material_graphs.insert(id.to_owned());
        self.step_delta.material_graphs.insert(id.to_owned());
    }

    pub fn record_mesh_asset(&mut self, scene: &Scene, id: &str) {
        record_map_key!(self, scene, mesh_assets, was_empty_mesh_assets, id);
        self.delta.touch_mesh_asset(id);
        self.step_delta.touch_mesh_asset(id);
    }

    pub fn record_mesh_asset_removed(&mut self, scene: &Scene, id: &str) {
        record_map_key!(self, scene, mesh_assets, was_empty_mesh_assets, id);
        self.delta.remove_mesh_asset(id);
        self.step_delta.remove_mesh_asset(id);
    }

    pub fn record_mesh_selection(&mut self, scene: &Scene, mesh_id: &str) {
        record_map_key!(
            self,
            scene,
            mesh_selections,
            was_empty_mesh_selections,
            mesh_id
        );
        self.delta.touch_mesh_selection(mesh_id);
        self.step_delta.touch_mesh_selection(mesh_id);
    }

    pub fn record_shape_keys(&mut self, scene: &Scene, mesh_id: &str) {
        record_map_key!(self, scene, shape_keys, was_empty_shape_keys, mesh_id);
        self.delta.shape_keys.insert(mesh_id.to_owned());
        self.step_delta.shape_keys.insert(mesh_id.to_owned());
    }

    pub fn record_multires(&mut self, scene: &Scene, mesh_id: &str) {
        record_map_key!(self, scene, multires, was_empty_multires, mesh_id);
        self.delta.multires.insert(mesh_id.to_owned());
        self.step_delta.multires.insert(mesh_id.to_owned());
    }

    pub fn record_lod_asset(&mut self, scene: &Scene, mesh_id: &str) {
        record_map_key!(self, scene, lod_assets, was_empty_lod_assets, mesh_id);
        self.delta.lod_assets.insert(mesh_id.to_owned());
        self.step_delta.lod_assets.insert(mesh_id.to_owned());
    }

    pub fn record_skin_binding(&mut self, scene: &Scene, mesh_id: &str) {
        record_map_key!(self, scene, skin_bindings, was_empty_skin_bindings, mesh_id);
        self.delta.skin_bindings.insert(mesh_id.to_owned());
        self.step_delta.skin_bindings.insert(mesh_id.to_owned());
    }

    pub fn record_lightmap(&mut self, scene: &Scene, entity_id: &str) {
        if self.was_empty_lightmaps.is_none() {
            self.was_empty_lightmaps = Some(scene.lightmaps.is_empty());
        }
        self.lightmaps
            .entry(entity_id.to_owned())
            .or_insert_with(|| scene.lightmaps.get(entity_id).cloned());
    }

    pub fn record_character(&mut self, scene: &Scene, entity_id: &str) {
        record_map_key!(self, scene, characters, was_empty_characters, entity_id);
        self.delta.characters.insert(entity_id.to_owned());
        self.step_delta.characters.insert(entity_id.to_owned());
    }

    pub fn record_camera_lens(&mut self, scene: &Scene, entity_id: &str) {
        record_map_key!(self, scene, camera_lens, was_empty_camera_lens, entity_id);
        self.delta.camera_lens.insert(entity_id.to_owned());
        self.step_delta.camera_lens.insert(entity_id.to_owned());
    }

    #[cfg(test)]
    pub fn record_conflict(&mut self, scene: &Scene, path: &str) {
        record_map_key!(self, scene, conflicts, was_empty_conflicts, path);
    }

    pub fn record_modifiers(&mut self, scene: &Scene, entity_id: &str) {
        record_map_key!(self, scene, modifiers, was_empty_modifiers, entity_id);
        self.delta.modifiers.insert(entity_id.to_owned());
        self.step_delta.modifiers.insert(entity_id.to_owned());
    }

    pub fn record_cloth(&mut self, scene: &Scene, entity_id: &str) {
        record_map_key!(self, scene, cloth, was_empty_cloth, entity_id);
        self.delta.cloth.insert(entity_id.to_owned());
        self.step_delta.cloth.insert(entity_id.to_owned());
    }

    pub fn record_softbody(&mut self, scene: &Scene, entity_id: &str) {
        record_map_key!(self, scene, softbodies, was_empty_softbodies, entity_id);
        self.delta.softbodies.insert(entity_id.to_owned());
        self.step_delta.softbodies.insert(entity_id.to_owned());
    }

    pub fn record_geometry_cache(&mut self, scene: &Scene, entity_id: &str) {
        record_map_key!(
            self,
            scene,
            geometry_caches,
            was_empty_geometry_caches,
            entity_id
        );
        self.delta.geometry_caches.insert(entity_id.to_owned());
        self.step_delta.geometry_caches.insert(entity_id.to_owned());
    }

    #[cfg(test)]
    pub fn record_ragdoll(&mut self, scene: &Scene, id: &str) {
        record_map_key!(self, scene, ragdolls, was_empty_ragdolls, id);
        self.delta.ragdolls.insert(id.to_owned());
        self.step_delta.ragdolls.insert(id.to_owned());
    }

    #[cfg(test)]
    pub fn record_image(&mut self, scene: &Scene, id: &str) {
        record_map_key!(self, scene, images, was_empty_images, id);
        self.delta.images.insert(id.to_owned());
        self.step_delta.images.insert(id.to_owned());
    }

    pub fn record_collection(&mut self, scene: &Scene, id: &str) {
        record_map_key!(self, scene, collections, was_empty_collections, id);
        self.delta.touch_collection(id);
        self.step_delta.touch_collection(id);
    }

    pub fn record_door(&mut self, scene: &Scene, id: &str) {
        if !self.doors.contains_key(id) {
            self.doors
                .insert(id.to_owned(), scene.doors.get(id).cloned());
        }
        self.delta.touch_door(id);
        self.step_delta.touch_door(id);
    }

    pub fn record_physics_body(&mut self, scene: &Scene, id: &str) {
        record_map_key!(self, scene, physics_bodies, was_empty_physics_bodies, id);
        self.delta.physics_bodies.insert(id.to_owned());
        self.step_delta.physics_bodies.insert(id.to_owned());
    }

    pub fn record_physics_collider(&mut self, scene: &Scene, id: &str) {
        record_map_key!(
            self,
            scene,
            physics_colliders,
            was_empty_physics_colliders,
            id
        );
        self.delta.physics_colliders.insert(id.to_owned());
        self.step_delta.physics_colliders.insert(id.to_owned());
    }

    pub fn record_game(&mut self, scene: &Scene) {
        if self.game.is_none() {
            self.game = Some(scene.game.clone());
        }
        self.delta.game = true;
        self.step_delta.game = true;
    }

    pub fn record_object_context(&mut self, scene: &Scene) {
        if self.object_context.is_none() {
            self.object_context = Some(scene.object_context.clone());
        }
        self.delta.object_context = true;
        self.step_delta.object_context = true;
    }

    pub fn record_time_seconds(&mut self, scene: &Scene) {
        self.time_seconds.get_or_insert(scene.time_seconds);
        self.delta.time_seconds = true;
        self.step_delta.time_seconds = true;
    }

    pub fn record_active_camera(&mut self, scene: &Scene) {
        if self.active_camera.is_none() {
            self.active_camera = Some(scene.active_camera.clone());
        }
        self.delta.active_camera = true;
        self.step_delta.active_camera = true;
    }

    pub fn record_annotation_push(&mut self, scene: &Scene) {
        let idx = scene.annotations.len();
        self.annotations_orig_len.get_or_insert(idx);
        self.delta.touch_annotation(idx);
        self.step_delta.touch_annotation(idx);
    }

    /// Captures a full backup of the pre-call scene if an arbitrary `&mut Scene` edit runs.
    pub fn ensure_full_backup(&mut self, scene: &Scene) {
        if self.full_backup.is_none() {
            let mut backup = scene.clone();
            self.rollback_tracked(&mut backup);
            self.full_backup = Some(backup);
        }
        self.delta.full = true;
        self.step_delta.full = true;
    }

    /// Reverts all tracked mutations back onto `scene` in `O(changed)` time.
    pub fn rollback_tracked(&self, scene: &mut Scene) {
        fn restore_map<V: Clone>(
            map: &mut BTreeMap<String, V>,
            saved: &BTreeMap<String, Option<V>>,
        ) {
            for (k, v) in saved {
                match v {
                    Some(val) => {
                        map.insert(k.clone(), val.clone());
                    }
                    None => {
                        map.remove(k);
                    }
                }
            }
        }
        restore_map(&mut scene.entities, &self.entities);
        restore_map(&mut scene.materials, &self.materials);
        restore_map(&mut scene.mesh_assets, &self.mesh_assets);
        restore_map(&mut scene.mesh_selections, &self.mesh_selections);
        restore_map(&mut scene.collections, &self.collections);
        restore_map(&mut scene.doors, &self.doors);
        restore_map(&mut scene.physics_bodies, &self.physics_bodies);
        restore_map(&mut scene.physics_colliders, &self.physics_colliders);
        restore_map(&mut scene.physics_joints, &self.physics_joints);
        restore_map(&mut scene.physics_fields, &self.physics_fields);
        restore_map(&mut scene.actions, &self.actions);
        restore_map(&mut scene.drivers, &self.drivers);
        restore_map(&mut scene.shape_keys, &self.shape_keys);
        restore_map(&mut scene.images, &self.images);
        restore_map(&mut scene.textures, &self.textures);
        restore_map(&mut scene.lightmaps, &self.lightmaps);
        restore_map(&mut scene.rigs, &self.rigs);
        restore_map(&mut scene.skin_bindings, &self.skin_bindings);
        restore_map(&mut scene.characters, &self.characters);
        restore_map(&mut scene.cloth, &self.cloth);
        restore_map(&mut scene.softbodies, &self.softbodies);
        restore_map(&mut scene.ragdolls, &self.ragdolls);
        restore_map(&mut scene.constraints, &self.constraints);
        restore_map(&mut scene.curves, &self.curves);
        restore_map(&mut scene.modifiers, &self.modifiers);
        restore_map(&mut scene.procedural_graphs, &self.procedural_graphs);
        restore_map(&mut scene.procedural_bindings, &self.procedural_bindings);
        restore_map(&mut scene.material_graphs, &self.material_graphs);
        restore_map(&mut scene.asset_libraries, &self.asset_libraries);
        restore_map(&mut scene.asset_links, &self.asset_links);
        restore_map(&mut scene.asset_tags, &self.asset_tags);
        restore_map(&mut scene.conflicts, &self.conflicts);
        restore_map(&mut scene.budgets, &self.budgets);
        restore_map(&mut scene.sim_caches, &self.sim_caches);
        restore_map(&mut scene.terrains, &self.terrains);
        restore_map(&mut scene.exclusion_shapes, &self.exclusion_shapes);
        restore_map(&mut scene.pcg_graphs, &self.pcg_graphs);
        restore_map(&mut scene.multires, &self.multires);
        restore_map(&mut scene.lights, &self.lights);
        restore_map(&mut scene.camera_lens, &self.camera_lens);
        restore_map(&mut scene.sequences, &self.sequences);
        restore_map(&mut scene.composite_graphs, &self.composite_graphs);
        restore_map(&mut scene.tracking_clips, &self.tracking_clips);
        restore_map(&mut scene.masks, &self.masks);
        restore_map(&mut scene.media_clips, &self.media_clips);
        restore_map(&mut scene.edits, &self.edits);
        restore_map(&mut scene.drawings, &self.drawings);
        if let Some(env) = &self.environment {
            scene.environment = env.clone();
        }
        if let Some(cv) = &self.color_view {
            scene.color_view = cv.clone();
        }
        restore_map(&mut scene.lod_assets, &self.lod_assets);
        restore_map(&mut scene.nla_tracks, &self.nla_tracks);
        restore_map(&mut scene.anim_graphs, &self.anim_graphs);
        restore_map(&mut scene.retarget_maps, &self.retarget_maps);
        restore_map(&mut scene.particle_systems, &self.particle_systems);
        restore_map(&mut scene.fractures, &self.fractures);
        restore_map(&mut scene.gas_domains, &self.gas_domains);
        restore_map(&mut scene.liquid_domains, &self.liquid_domains);
        if let Some(sky) = &self.sky {
            scene.sky = sky.clone();
        }
        restore_map(&mut scene.waters, &self.waters);
        restore_map(&mut scene.roads, &self.roads);
        restore_map(&mut scene.geometry_caches, &self.geometry_caches);
        restore_map(&mut scene.plugins, &self.plugins);
        if let Some(orig_len) = self.annotations_orig_len {
            scene.annotations.truncate(orig_len);
            for (idx, ann) in &self.annotations_saved {
                match (*idx).cmp(&scene.annotations.len()) {
                    std::cmp::Ordering::Less => scene.annotations[*idx] = ann.clone(),
                    std::cmp::Ordering::Equal => scene.annotations.push(ann.clone()),
                    std::cmp::Ordering::Greater => {}
                }
            }
        }
        if let Some(t) = self.time_seconds {
            scene.time_seconds = t;
        }
        if let Some(pt) = self.previous_time_seconds {
            scene.previous_time_seconds = pt;
        }
        if let Some(cam) = &self.active_camera {
            scene.active_camera = cam.clone();
        }
        if let Some(ctx) = &self.authoring_context {
            scene.authoring_context = ctx.clone();
        }
        if let Some(ctx) = &self.object_context {
            scene.object_context = ctx.clone();
        }
        if let Some(rs) = &self.render_settings {
            scene.render_settings = rs.clone();
        }
        if let Some(wp) = &self.world_partition {
            scene.world_partition = wp.clone();
        }
        if let Some(game) = &self.game {
            scene.game = game.clone();
        }
    }

    /// Reverts the scene to its exact pre-call state (using `full_backup` if present).
    pub fn rollback(self, scene: &mut Scene) {
        if let Some(backup) = self.full_backup {
            *scene = backup;
        } else {
            self.rollback_tracked(scene);
        }
    }
}

/// Validates ONLY the items touched in `delta` and their affected referrers/parent chains.
///
/// Precondition: the scene was valid according to `Scene::validate()` before the edits recorded
/// in `delta` were applied. Falls back to `scene.validate()` whenever `delta.full` is true.
pub(crate) fn validate(scene: &Scene, delta: &SceneDelta) -> Result<()> {
    if delta.full {
        return scene.validate();
    }
    if scene.schema_version != 1 {
        return fail("unsupported scene schema version");
    }
    if delta.time_seconds && (!scene.time_seconds.is_finite() || scene.time_seconds < 0.0) {
        return fail("scene time must be finite and nonnegative");
    }
    if delta.previous_time_seconds {
        if let Some(prev) = scene.previous_time_seconds {
            if !prev.is_finite() || prev < 0.0 {
                return fail("previous_time_seconds must be finite and nonnegative");
            }
        }
    }
    if delta.render_settings {
        if let Some(settings) = &scene.render_settings {
            settings.validate()?;
        }
    }
    if delta.world_partition {
        crate::world_partition::validate(scene)?;
    }
    // Mesh assets added/modified.
    for id in &delta.mesh_assets {
        if let Some(asset) = scene.mesh_assets.get(id) {
            if !valid_id(id) {
                return fail(format!("invalid mesh asset ID: {id}"));
            }
            scene.check_mesh_pub(id, asset)?;
        }
    }
    // Mesh selections referencing dirty or removed mesh assets.
    for mesh_id in &delta.mesh_selections {
        if let Some(selections) = scene.mesh_selections.get(mesh_id) {
            if !scene.mesh_assets.contains_key(mesh_id) {
                return fail(format!(
                    "mesh selection refers to missing mesh asset: {mesh_id}"
                ));
            }
            for name in selections.keys() {
                if !valid_id(name) {
                    return fail(format!("invalid mesh selection name: {name}"));
                }
            }
        }
    }
    for mesh_id in &delta.mesh_assets_removed {
        if scene.mesh_selections.contains_key(mesh_id) {
            return fail(format!(
                "mesh selection refers to missing mesh asset: {mesh_id}"
            ));
        }
        if scene.shape_keys.contains_key(mesh_id) {
            return fail(format!(
                "shape_keys refers to missing mesh asset: {mesh_id}"
            ));
        }
        if scene.skin_bindings.contains_key(mesh_id) {
            return fail(format!(
                "skin_bindings refers to missing mesh asset: {mesh_id}"
            ));
        }
        if scene.multires.contains_key(mesh_id) {
            return fail(format!("multires refers to missing mesh asset: {mesh_id}"));
        }
    }
    for mesh_id in &delta.multires {
        if let Some(hierarchy) = scene.multires.get(mesh_id) {
            crate::sculpt::validate_entry(scene, mesh_id, hierarchy)?;
        }
    }
    for mesh_id in &delta.mesh_assets_removed {
        if scene.lod_assets.contains_key(mesh_id) {
            return fail(format!(
                "lod_assets refers to missing mesh asset: {mesh_id}"
            ));
        }
        if scene.geometry_caches.values().any(|c| c.mesh == *mesh_id) {
            return fail(format!(
                "geometry_caches refers to missing mesh asset: {mesh_id}"
            ));
        }
    }
    for entity_id in &delta.geometry_caches {
        if let Some(cache) = scene.geometry_caches.get(entity_id) {
            crate::geom_cache::validate_entry(scene, entity_id, cache)?;
        }
    }
    for mesh_id in &delta.shape_keys {
        if let Some(mesh_keys) = scene.shape_keys.get(mesh_id) {
            crate::shapekey::validate_entry(scene, mesh_id, mesh_keys)?;
        }
    }
    for mesh_id in &delta.lod_assets {
        if let Some(entry) = scene.lod_assets.get(mesh_id) {
            crate::lod::validate_entry(scene, mesh_id, entry)?;
        }
    }
    for rig_id in &delta.rigs {
        if let Some(rig_data) = scene.rigs.get(rig_id) {
            crate::motion::validate_rig(rig_id, rig_data)?;
        }
    }
    for mesh_id in &delta.skin_bindings {
        if let Some(binding) = scene.skin_bindings.get(mesh_id) {
            crate::motion::validate_binding(scene, mesh_id, binding)?;
        }
    }
    if !delta.constraints.is_empty() || !delta.rigs.is_empty() || !delta.entities_removed.is_empty()
    {
        crate::constraints::validate(scene)?;
    }
    for id in &delta.curves {
        if let Some(curve) = scene.curves.get(id) {
            crate::curve::validate_curve(id, curve)?;
        }
    }
    if !delta.modifiers.is_empty() || !delta.entities_removed.is_empty() {
        crate::modifier::validate(scene)?;
    }
    if !delta.material_graphs.is_empty() || !delta.materials_removed.is_empty() {
        crate::material_graph::validate_scene(scene)?;
    }
    if !delta.asset_libraries.is_empty()
        || !delta.asset_links.is_empty()
        || !delta.asset_tags.is_empty()
    {
        crate::asset_lib::validate(scene)?;
    }
    if !delta.terrains.is_empty() {
        crate::terrain::validate(scene)?;
    }
    if !delta.exclusion_shapes.is_empty() || !delta.pcg_graphs.is_empty() {
        crate::pcg::validate(scene)?;
    }
    if !delta.lights.is_empty() {
        crate::lighting::validate_lights(&scene.lights).map_err(|e| SceneError(e.message))?;
    }
    if !delta.camera_lens.is_empty() {
        for (cam_id, lens) in &scene.camera_lens {
            if !valid_id(cam_id) {
                return fail(format!("invalid camera_lens entity ID: {cam_id}"));
            }
            match scene.entities.get(cam_id).map(|e| &e.content) {
                Some(EntityKind::Camera { .. }) => {}
                _ => {
                    return fail(format!(
                        "camera_lens refers to missing or non-camera entity: {cam_id}"
                    ));
                }
            }
            lens.validate().map_err(|e| SceneError(e.message))?;
        }
    }
    if !delta.sequences.is_empty() || !delta.entities_removed.is_empty() {
        crate::sequence::validate(scene)?;
    }
    if !delta.composite_graphs.is_empty() {
        crate::composite::validate(scene)?;
    }
    if !delta.tracking_clips.is_empty() {
        crate::tracking_mask::validate_clips(scene)?;
    }
    if !delta.masks.is_empty() {
        crate::tracking_mask::validate_masks(scene)?;
    }
    if !delta.media_clips.is_empty() || !delta.edits.is_empty() {
        crate::edit_timeline::validate(scene)?;
    }
    if !delta.drawings.is_empty() {
        crate::drawing::validate(scene)?;
    }
    if delta.environment {
        if let Some(env) = &scene.environment {
            crate::lighting::validate_environment(env).map_err(|e| SceneError(e.message))?;
        }
    }
    if delta.color_view {
        if let Some(cv) = &scene.color_view {
            crate::color_mgmt::validate_color_view(cv).map_err(|e| SceneError(e.message))?;
        }
    }
    if !delta.nla_tracks.is_empty()
        || !delta.anim_graphs.is_empty()
        || !delta.rigs.is_empty()
        || !delta.actions.is_empty()
    {
        crate::anim_graph::validate(scene)?;
    }
    if !delta.retarget_maps.is_empty() || !delta.rigs.is_empty() {
        crate::retarget::validate(scene)?;
    }
    if delta.sky {
        crate::sky::validate(scene)?;
    }
    if !delta.waters.is_empty() || !delta.roads.is_empty() {
        crate::water_road::validate(scene)?;
    }
    for id in &delta.plugins {
        if let Some(record) = scene.plugins.get(id) {
            crate::plugin::validate_record(id, record)?;
        }
    }
    for id in &delta.images {
        if let Some(image) = scene.images.get(id) {
            crate::image::validate_entry(id, image)?;
        }
    }
    for id in &delta.textures {
        if let Some(tex) = scene.textures.get(id) {
            crate::texture::check_texture_dimensions(tex.width, tex.height, 16, id)?;
        }
    }
    for name in &delta.budgets {
        if let Some(spec) = scene.budgets.get(name) {
            crate::budget::validate_entry(name, spec)?;
        }
    }
    for id in &delta.lightmaps {
        if let Some(binding) = scene.lightmaps.get(id) {
            if !scene.entities.contains_key(id) {
                return fail(format!("lightmap binding references missing entity: {id}"));
            }
            if !scene.textures.contains_key(&binding.texture) {
                return fail(format!(
                    "lightmap binding for {id} references missing texture: {}",
                    binding.texture
                ));
            }
            if binding.uv_layer.is_empty() {
                return fail(format!("lightmap binding for {id} has an empty uv_layer"));
            }
        }
    }
    // Parent hierarchy check only when any parent link changed or entity was removed.
    if !delta.entities_parent_changed.is_empty() {
        transforms::parents_first(&scene.entities)?;
    }
    // Transform and entity checks for touched entities.
    for id in &delta.entities {
        let Some(entity) = scene.entities.get(id) else {
            continue;
        };
        if !valid_id(id) {
            return fail(format!("invalid entity ID: {id}"));
        }
        transforms::local_matrix(&entity.transform)
            .map_err(|e| SceneError(format!("invalid transform: {id}: {e}")))?;
        transforms::parent_inverse_check(scene, id)?;
        match &entity.content {
            EntityKind::Empty => {}
            EntityKind::Instance { collection } => {
                if !scene.collections.contains_key(collection) {
                    return fail(format!(
                        "entity/{id} refers to the missing collection {collection}"
                    ));
                }
            }
            EntityKind::Mesh { geometry, material } => {
                let sizes: &[f64] = match geometry {
                    Geometry::Cube { size } => size,
                    Geometry::Plane { size } => size,
                    Geometry::Asset { id: mesh_id } => {
                        if !scene.mesh_assets.contains_key(mesh_id) {
                            return fail(format!("missing mesh asset: {mesh_id}"));
                        }
                        &[]
                    }
                };
                if !sizes.iter().all(|n| n.is_finite()) || sizes.iter().any(|n| *n <= 0.0) {
                    return fail(format!("invalid geometry size: {id}"));
                }
                if material
                    .as_ref()
                    .is_some_and(|m| !scene.materials.contains_key(m))
                {
                    return fail(format!("missing material: {id}"));
                }
            }
            EntityKind::Camera {
                vertical_fov_degrees,
                near,
                far,
            } => {
                if ![*vertical_fov_degrees, *near, *far]
                    .iter()
                    .all(|n| n.is_finite())
                    || *vertical_fov_degrees <= 0.0
                    || *vertical_fov_degrees >= 180.0
                    || *near <= 0.0
                    || *far <= *near
                {
                    return fail(format!("invalid camera: {id}"));
                }
            }
            EntityKind::Light { color, intensity } => {
                if !color.iter().all(|n| n.is_finite())
                    || color.iter().any(|n| *n < 0.0)
                    || !intensity.is_finite()
                    || *intensity < 0.0
                {
                    return fail(format!("invalid light: {id}"));
                }
            }
        }
    }
    // If a mesh asset was removed, ensure no entity still references it.
    if !delta.mesh_assets_removed.is_empty() {
        for entity in scene.entities.values() {
            if let EntityKind::Mesh {
                geometry: Geometry::Asset { id },
                ..
            } = &entity.content
            {
                if delta.mesh_assets_removed.contains(id) {
                    return fail(format!("missing mesh asset: {id}"));
                }
            }
        }
    }
    // Dirty materials.
    for id in &delta.materials {
        if let Some(material) = scene.materials.get(id) {
            if !valid_id(id)
                || !material.base_color.iter().all(|n| n.is_finite())
                || material.base_color.iter().any(|v| !(0.0..=1.0).contains(v))
                || ![material.roughness, material.metallic]
                    .iter()
                    .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
            {
                return fail(format!("invalid material: {id}"));
            }
        }
    }
    // If a material was removed, check entities and loaded meshes.
    if !delta.materials_removed.is_empty() {
        for (id, asset) in &scene.mesh_assets {
            scene.check_mesh_pub(id, asset)?;
        }
        for (id, entity) in &scene.entities {
            if let EntityKind::Mesh {
                material: Some(m), ..
            } = &entity.content
            {
                if delta.materials_removed.contains(m) {
                    return fail(format!("missing material: {id}"));
                }
            }
        }
    }
    // Dirty collections.
    for id in &delta.collections {
        if let Some(collection) = scene.collections.get(id) {
            if !valid_id(id) {
                return fail(format!("invalid collection ID: {id}"));
            }
            for member in &collection.entities {
                if !scene.entities.contains_key(member) {
                    return fail(format!(
                        "collection/{id} refers to the missing entity {member}"
                    ));
                }
            }
        }
    }
    // If an entity or collection was removed, check all references.
    if !delta.entities_removed.is_empty() || !delta.collections_removed.is_empty() {
        references::check(scene)?;
    }
    // Active camera check when active_camera or the active camera entity changed.
    if delta.active_camera
        || scene
            .active_camera
            .as_ref()
            .is_some_and(|cam| delta.entities.contains(cam))
    {
        if let Some(id) = &scene.active_camera {
            if !matches!(
                scene.entities.get(id).map(|e| &e.content),
                Some(EntityKind::Camera { .. })
            ) {
                return fail("active camera must refer to a camera entity");
            }
        }
    }
    // Door checks when a door changed OR a door-controlled entity changed.
    if !delta.doors.is_empty() || !delta.entities_removed.is_empty() {
        let mut controlled = BTreeSet::new();
        for (id, door) in &scene.doors {
            if !valid_id(id)
                || !controlled.insert(&door.entity)
                || !crate::scene::unit_rotation(&door.closed_rotation)
                || !crate::scene::unit_rotation(&door.open_rotation)
                || !door.duration_seconds.is_finite()
                || door.duration_seconds <= 0.0
                || !door.progress.is_finite()
                || !(0.0..=1.0).contains(&door.progress)
            {
                return fail(format!("invalid door: {id}"));
            }
            let Some(entity) = scene.entities.get(&door.entity) else {
                return fail(format!(
                    "door/{id} refers to the missing entity {}",
                    door.entity
                ));
            };
            if !door.agrees_with(&entity.transform) {
                return fail(format!("door rotation disagrees with progress: {id}"));
            }
        }
    } else if !scene.doors.is_empty() && !delta.entities.is_empty() {
        for (id, door) in &scene.doors {
            if delta.entities.contains(&door.entity)
                && !door.agrees_with(&scene.entities[&door.entity].transform)
            {
                return fail(format!("door rotation disagrees with progress: {id}"));
            }
        }
    }
    // Annotations check for touched indices (or all if an entity was removed).
    if !delta.entities_removed.is_empty() {
        for note in &scene.annotations {
            if note.text.trim().is_empty() || !note.position.iter().all(|n| n.is_finite()) {
                return fail("invalid annotation");
            }
        }
    } else if let Some(from) = delta.annotations_from {
        for (index, note) in scene.annotations.iter().enumerate().skip(from) {
            if let Some(entity) = &note.entity {
                if !scene.entities.contains_key(entity) {
                    return fail(format!(
                        "annotation/{index} refers to the missing entity {entity}"
                    ));
                }
            }
            if note.text.trim().is_empty() || !note.position.iter().all(|n| n.is_finite()) {
                return fail("invalid annotation");
            }
        }
    }
    // Physics, game, instances, anim checks only when relevant fields changed or entities/materials removed.
    if !delta.entities_removed.is_empty()
        || !delta.physics_bodies.is_empty()
        || !delta.physics_colliders.is_empty()
        || !delta.physics_joints.is_empty()
        || !delta.physics_fields.is_empty()
        || !delta.characters.is_empty()
        || !delta.ragdolls.is_empty()
    {
        crate::physics::validate(scene)?;
    }
    if !delta.entities_removed.is_empty() || !delta.cloth.is_empty() || !delta.entities.is_empty() {
        crate::cloth::validate(scene)?;
    }
    if !delta.entities_removed.is_empty()
        || !delta.softbodies.is_empty()
        || !delta.entities.is_empty()
    {
        crate::softbody::validate(scene)?;
    }
    if !delta.gas_domains.is_empty() {
        crate::gas::validate(scene)?;
    }
    if !delta.liquid_domains.is_empty() {
        crate::liquid::validate(scene)?;
    }
    if !delta.entities_removed.is_empty() || delta.game {
        crate::game::validate(scene)?;
    }
    let has_dirty_instance = delta.entities.iter().any(|id| {
        matches!(
            scene.entities.get(id).map(|e| &e.content),
            Some(EntityKind::Instance { .. })
        )
    });
    if !delta.collections.is_empty() || !delta.entities_removed.is_empty() || has_dirty_instance {
        instances::check(scene)?;
    }
    if !delta.entities_removed.is_empty()
        || !delta.procedural_graphs.is_empty()
        || !delta.procedural_bindings.is_empty()
    {
        crate::procedural::validate(scene)?;
    }
    if !delta.entities_removed.is_empty()
        || !delta.materials_removed.is_empty()
        || !delta.mesh_assets_removed.is_empty()
        || !delta.shape_keys.is_empty()
        || !delta.multires.is_empty()
        || !delta.rigs.is_empty()
        || !delta.constraints.is_empty()
        || !delta.actions.is_empty()
        || !delta.drivers.is_empty()
    {
        crate::anim::validate(scene)?;
    } else if !scene.actions.is_empty() || !scene.drivers.is_empty() {
        // An entity kind swap (e.g., light -> cube) can invalidate an animation target or driver variable.
        for id in &delta.entities {
            if scene
                .actions
                .values()
                .any(|a| a.channels.keys().any(|p| p.contains(id.as_str())))
                || scene.drivers.iter().any(|(target_ptr, d)| {
                    target_ptr.contains(id.as_str())
                        || d.variables.values().any(|p| p.contains(id.as_str()))
                })
            {
                crate::anim::validate(scene)?;
                break;
            }
        }
    }
    Ok(())
}

/// Result of computing an incremental edit patch in `O(changed)` time.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct IncrementalPatch {
    pub patch: Vec<Change>,
    pub changes: Value,
}

fn to_sorted_value(value: &impl Serialize) -> Value {
    let mut val = serde_json::to_value(value).expect("scene value is JSON");
    val.sort_all_objects();
    val
}

fn mesh_handle_value(handle: &MeshHandle) -> Value {
    json!({ "asset": handle.id().to_string() })
}

/// Builds the exact `Vec<history::Change>` and `changes` JSON for a tracked edit in `O(changed)`.
pub(crate) fn build_patch(undo: &SceneUndo, after: &Scene) -> IncrementalPatch {
    let mut patch = Vec::new();
    let mut changes = Map::new();
    let mut changed_fields: Vec<&'static str> = Vec::new();

    macro_rules! diff_map {
        ($field:literal, $map:ident, $omittable:expr, $empty_flag:expr, $val_fn:expr) => {
            if !undo.$map.is_empty() {
                let before_empty = $empty_flag.unwrap_or(false);
                let after_empty = after.$map.is_empty();
                if $omittable && (before_empty || after_empty) {
                    if !(before_empty && after_empty) {
                        if before_empty {
                            // Whole map field was absent and is now non-empty.
                            let mut obj = Map::new();
                            let mut added = Vec::new();
                            for (k, v) in &after.$map {
                                added.push(Value::String(k.clone()));
                                obj.insert(k.clone(), ($val_fn)(v));
                            }
                            patch.push(Change {
                                field: $field.into(),
                                key: None,
                                before: None,
                                after: Some(Value::Object(obj)),
                            });
                            if !added.is_empty() {
                                changes.insert($field.into(), json!({ "added": added }));
                            }
                        } else {
                            // Whole map field was non-empty and is now absent.
                            let mut obj = Map::new();
                            let mut removed = Vec::new();
                            for (k, old) in &undo.$map {
                                if let Some(val) = old {
                                    removed.push(Value::String(k.clone()));
                                    obj.insert(k.clone(), ($val_fn)(val));
                                }
                            }
                            patch.push(Change {
                                field: $field.into(),
                                key: None,
                                before: Some(Value::Object(obj)),
                                after: None,
                            });
                            if !removed.is_empty() {
                                changes.insert($field.into(), json!({ "removed": removed }));
                            }
                        }
                    }
                } else {
                    let mut added = Vec::new();
                    let mut changed = Vec::new();
                    let mut removed = Vec::new();
                    for (k, old_opt) in &undo.$map {
                        let old_val = old_opt.as_ref().map($val_fn);
                        let new_val = after.$map.get(k).map($val_fn);
                        if !history::same(old_val.as_ref(), new_val.as_ref()) {
                            patch.push(Change {
                                field: $field.into(),
                                key: Some(Key::Name(k.clone())),
                                before: old_val.clone(),
                                after: new_val.clone(),
                            });
                        }
                        match (old_val, new_val) {
                            (None, Some(_)) => added.push(Value::String(k.clone())),
                            (Some(_), None) => removed.push(Value::String(k.clone())),
                            (Some(a), Some(b)) if a != b => {
                                changed.push(Value::String(k.clone()));
                            }
                            _ => {}
                        }
                    }
                    let mut entry = Map::new();
                    if !added.is_empty() {
                        entry.insert("added".into(), Value::Array(added));
                    }
                    if !changed.is_empty() {
                        entry.insert("changed".into(), Value::Array(changed));
                    }
                    if !removed.is_empty() {
                        entry.insert("removed".into(), Value::Array(removed));
                    }
                    if !entry.is_empty() {
                        changes.insert($field.into(), Value::Object(entry));
                    }
                }
            }
        };
    }

    // Emit fields in strict UTF-8 byte order matching `history::between`.
    diff_map!(
        "actions",
        actions,
        true,
        undo.was_empty_actions,
        to_sorted_value
    );
    if let Some(ref old_cam) = undo.active_camera {
        let old_val = to_sorted_value(old_cam);
        let new_val = to_sorted_value(&after.active_camera);
        if !history::identical(&old_val, &new_val) {
            patch.push(Change {
                field: "active_camera".into(),
                key: None,
                before: Some(old_val.clone()),
                after: Some(new_val.clone()),
            });
        }
        if old_val != new_val {
            changed_fields.push("active_camera");
        }
    }
    if let Some(orig_len) = undo.annotations_orig_len {
        let new_len = after.annotations.len();
        let mut added = Vec::new();
        let mut changed = Vec::new();
        let mut removed = Vec::new();
        let mut indices: Vec<usize> = (0..new_len).collect();
        indices.extend((new_len..orig_len).rev());
        for idx in indices {
            let old_ann = if idx < orig_len {
                undo.annotations_saved
                    .get(&idx)
                    .or_else(|| after.annotations.get(idx))
                    .map(to_sorted_value)
            } else {
                None
            };
            let new_ann = after.annotations.get(idx).map(to_sorted_value);
            if !history::same(old_ann.as_ref(), new_ann.as_ref()) {
                patch.push(Change {
                    field: "annotations".into(),
                    key: Some(Key::Index(idx)),
                    before: old_ann.clone(),
                    after: new_ann.clone(),
                });
            }
            match (old_ann, new_ann) {
                (None, Some(_)) => added.push(json!(idx)),
                (Some(_), None) => removed.push(json!(idx)),
                (Some(a), Some(b)) if a != b => changed.push(json!(idx)),
                _ => {}
            }
        }
        removed.sort_by_key(|v| v.as_u64().unwrap_or(0));
        let mut entry = Map::new();
        if !added.is_empty() {
            entry.insert("added".into(), Value::Array(added));
        }
        if !changed.is_empty() {
            entry.insert("changed".into(), Value::Array(changed));
        }
        if !removed.is_empty() {
            entry.insert("removed".into(), Value::Array(removed));
        }
        if !entry.is_empty() {
            changes.insert("annotations".into(), Value::Object(entry));
        }
    }
    if let Some(ref old_ctx) = undo.authoring_context {
        let old_val = old_ctx.clone().map(|mut v| {
            v.sort_all_objects();
            v
        });
        let new_val = after.authoring_context.clone().map(|mut v| {
            v.sort_all_objects();
            v
        });
        let dummy_before = old_val
            .map(|c| json!({ "authoring_context": c }))
            .unwrap_or_else(|| json!({}));
        let dummy_after = new_val
            .map(|c| json!({ "authoring_context": c }))
            .unwrap_or_else(|| json!({}));
        patch.extend(history::between(&dummy_before, &dummy_after));
        let diff = crate::changes::between(&dummy_before, &dummy_after);
        if let Some(d) = diff.get("authoring_context") {
            changes.insert("authoring_context".into(), d.clone());
        } else if diff.get("fields").is_some() {
            changed_fields.push("authoring_context");
        }
    }
    diff_map!(
        "budgets",
        budgets,
        true,
        undo.was_empty_budgets,
        to_sorted_value
    );
    diff_map!(
        "anim_graphs",
        anim_graphs,
        true,
        undo.was_empty_anim_graphs,
        to_sorted_value
    );
    diff_map!(
        "collections",
        collections,
        true,
        undo.was_empty_collections,
        to_sorted_value
    );
    diff_map!(
        "conflicts",
        conflicts,
        true,
        undo.was_empty_conflicts,
        to_sorted_value
    );
    diff_map!(
        "constraints",
        constraints,
        true,
        undo.was_empty_constraints,
        to_sorted_value
    );
    diff_map!(
        "curves",
        curves,
        true,
        undo.was_empty_curves,
        to_sorted_value
    );
    diff_map!("doors", doors, false, None::<bool>, to_sorted_value);
    diff_map!(
        "drivers",
        drivers,
        true,
        undo.was_empty_drivers,
        to_sorted_value
    );
    diff_map!(
        "material_graphs",
        material_graphs,
        true,
        undo.was_empty_material_graphs,
        to_sorted_value
    );
    diff_map!(
        "lights",
        lights,
        true,
        undo.was_empty_lights,
        to_sorted_value
    );
    diff_map!(
        "camera_lens",
        camera_lens,
        true,
        undo.was_empty_camera_lens,
        to_sorted_value
    );
    diff_map!(
        "sequences",
        sequences,
        true,
        undo.was_empty_sequences,
        to_sorted_value
    );
    diff_map!(
        "composite_graphs",
        composite_graphs,
        true,
        undo.was_empty_composite_graphs,
        to_sorted_value
    );
    diff_map!(
        "tracking_clips",
        tracking_clips,
        true,
        undo.was_empty_tracking_clips,
        to_sorted_value
    );
    diff_map!("masks", masks, true, undo.was_empty_masks, to_sorted_value);
    diff_map!(
        "media_clips",
        media_clips,
        true,
        undo.was_empty_media_clips,
        to_sorted_value
    );
    diff_map!("edits", edits, true, undo.was_empty_edits, to_sorted_value);
    diff_map!(
        "drawings",
        drawings,
        true,
        undo.was_empty_drawings,
        to_sorted_value
    );
    if let Some(ref old_env) = undo.environment {
        let old_val = old_env.as_ref().map(to_sorted_value);
        let new_val = after.environment.as_ref().map(to_sorted_value);
        let dummy_before = old_val
            .map(|r| json!({ "environment": r }))
            .unwrap_or_else(|| json!({}));
        let dummy_after = new_val
            .map(|r| json!({ "environment": r }))
            .unwrap_or_else(|| json!({}));
        patch.extend(history::between(&dummy_before, &dummy_after));
        let diff = crate::changes::between(&dummy_before, &dummy_after);
        if let Some(d) = diff.get("environment") {
            changes.insert("environment".into(), d.clone());
        } else if diff.get("fields").is_some() {
            changed_fields.push("environment");
        }
    }
    if let Some(ref old_cv) = undo.color_view {
        let old_val = old_cv.as_ref().map(to_sorted_value);
        let new_val = after.color_view.as_ref().map(to_sorted_value);
        let dummy_before = old_val
            .map(|r| json!({ "color_view": r }))
            .unwrap_or_else(|| json!({}));
        let dummy_after = new_val
            .map(|r| json!({ "color_view": r }))
            .unwrap_or_else(|| json!({}));
        patch.extend(history::between(&dummy_before, &dummy_after));
        let diff = crate::changes::between(&dummy_before, &dummy_after);
        if let Some(d) = diff.get("color_view") {
            changes.insert("color_view".into(), d.clone());
        } else if diff.get("fields").is_some() {
            changed_fields.push("color_view");
        }
    }
    if let Some(ref old_sky) = undo.sky {
        let old_val = old_sky.as_ref().map(to_sorted_value);
        let new_val = after.sky.as_ref().map(to_sorted_value);
        let dummy_before = old_val
            .map(|r| json!({ "sky": r }))
            .unwrap_or_else(|| json!({}));
        let dummy_after = new_val
            .map(|r| json!({ "sky": r }))
            .unwrap_or_else(|| json!({}));
        patch.extend(history::between(&dummy_before, &dummy_after));
        let diff = crate::changes::between(&dummy_before, &dummy_after);
        if let Some(d) = diff.get("sky") {
            changes.insert("sky".into(), d.clone());
        } else if diff.get("fields").is_some() {
            changed_fields.push("sky");
        }
    }
    diff_map!("entities", entities, false, None::<bool>, to_sorted_value);
    if let Some(ref old_game) = undo.game {
        let old_val = (!old_game.is_empty()).then(|| to_sorted_value(old_game));
        let new_val = (!after.game.is_empty()).then(|| to_sorted_value(&after.game));
        let dummy_before = old_val
            .map(|g| json!({ "game": g }))
            .unwrap_or_else(|| json!({}));
        let dummy_after = new_val
            .map(|g| json!({ "game": g }))
            .unwrap_or_else(|| json!({}));
        patch.extend(history::between(&dummy_before, &dummy_after));
        if let Some(diff) = crate::changes::between(&dummy_before, &dummy_after).get("game") {
            changes.insert("game".into(), diff.clone());
        }
    }
    diff_map!(
        "images",
        images,
        true,
        undo.was_empty_images,
        to_sorted_value
    );
    diff_map!(
        "textures",
        textures,
        true,
        undo.was_empty_textures,
        to_sorted_value
    );
    diff_map!(
        "lightmaps",
        lightmaps,
        true,
        undo.was_empty_lightmaps,
        to_sorted_value
    );
    diff_map!("materials", materials, false, None::<bool>, to_sorted_value);
    diff_map!(
        "mesh_assets",
        mesh_assets,
        true,
        undo.was_empty_mesh_assets,
        mesh_handle_value
    );
    diff_map!(
        "mesh_selections",
        mesh_selections,
        true,
        undo.was_empty_mesh_selections,
        to_sorted_value
    );
    diff_map!(
        "multires",
        multires,
        true,
        undo.was_empty_multires,
        to_sorted_value
    );
    if let Some(ref old_ctx) = undo.object_context {
        let old_val = old_ctx.clone().map(|mut v| {
            v.sort_all_objects();
            v
        });
        let new_val = after.object_context.clone().map(|mut v| {
            v.sort_all_objects();
            v
        });
        let dummy_before = old_val
            .map(|c| json!({ "object_context": c }))
            .unwrap_or_else(|| json!({}));
        let dummy_after = new_val
            .map(|c| json!({ "object_context": c }))
            .unwrap_or_else(|| json!({}));
        patch.extend(history::between(&dummy_before, &dummy_after));
        let diff = crate::changes::between(&dummy_before, &dummy_after);
        if let Some(d) = diff.get("object_context") {
            changes.insert("object_context".into(), d.clone());
        } else if diff.get("fields").is_some() {
            changed_fields.push("object_context");
        }
    }
    diff_map!(
        "characters",
        characters,
        true,
        undo.was_empty_characters,
        to_sorted_value
    );
    diff_map!("cloth", cloth, true, undo.was_empty_cloth, to_sorted_value);
    diff_map!(
        "softbodies",
        softbodies,
        true,
        undo.was_empty_softbodies,
        to_sorted_value
    );
    diff_map!(
        "modifiers",
        modifiers,
        true,
        undo.was_empty_modifiers,
        to_sorted_value
    );
    diff_map!(
        "asset_libraries",
        asset_libraries,
        true,
        undo.was_empty_asset_libraries,
        to_sorted_value
    );
    diff_map!(
        "asset_links",
        asset_links,
        true,
        undo.was_empty_asset_links,
        to_sorted_value
    );
    diff_map!(
        "asset_tags",
        asset_tags,
        true,
        undo.was_empty_asset_tags,
        to_sorted_value
    );
    diff_map!(
        "physics_bodies",
        physics_bodies,
        true,
        undo.was_empty_physics_bodies,
        to_sorted_value
    );
    diff_map!(
        "physics_colliders",
        physics_colliders,
        true,
        undo.was_empty_physics_colliders,
        to_sorted_value
    );
    diff_map!(
        "physics_fields",
        physics_fields,
        true,
        undo.was_empty_physics_fields,
        to_sorted_value
    );
    diff_map!(
        "physics_joints",
        physics_joints,
        true,
        undo.was_empty_physics_joints,
        to_sorted_value
    );
    diff_map!(
        "procedural_bindings",
        procedural_bindings,
        true,
        undo.was_empty_procedural_bindings,
        to_sorted_value
    );
    diff_map!(
        "procedural_graphs",
        procedural_graphs,
        true,
        undo.was_empty_procedural_graphs,
        to_sorted_value
    );
    diff_map!(
        "sim_caches",
        sim_caches,
        true,
        undo.was_empty_sim_caches,
        to_sorted_value
    );
    diff_map!(
        "particle_systems",
        particle_systems,
        true,
        undo.was_empty_particle_systems,
        to_sorted_value
    );
    diff_map!(
        "fractures",
        fractures,
        true,
        undo.was_empty_fractures,
        to_sorted_value
    );
    diff_map!(
        "gas_domains",
        gas_domains,
        true,
        undo.was_empty_gas_domains,
        to_sorted_value
    );
    diff_map!(
        "liquid_domains",
        liquid_domains,
        true,
        undo.was_empty_liquid_domains,
        to_sorted_value
    );
    diff_map!(
        "plugins",
        plugins,
        true,
        undo.was_empty_plugins,
        to_sorted_value
    );
    if let Some(ref old_rs) = undo.render_settings {
        let old_val = old_rs.as_ref().map(to_sorted_value);
        let new_val = after.render_settings.as_ref().map(to_sorted_value);
        let dummy_before = old_val
            .map(|r| json!({ "render_settings": r }))
            .unwrap_or_else(|| json!({}));
        let dummy_after = new_val
            .map(|r| json!({ "render_settings": r }))
            .unwrap_or_else(|| json!({}));
        patch.extend(history::between(&dummy_before, &dummy_after));
        let diff = crate::changes::between(&dummy_before, &dummy_after);
        if let Some(d) = diff.get("render_settings") {
            changes.insert("render_settings".into(), d.clone());
        } else if diff.get("fields").is_some() {
            changed_fields.push("render_settings");
        }
    }
    if let Some(ref old_wp) = undo.world_partition {
        let old_val = old_wp.as_ref().map(to_sorted_value);
        let new_val = after.world_partition.as_ref().map(to_sorted_value);
        let dummy_before = old_val
            .map(|r| json!({ "world_partition": r }))
            .unwrap_or_else(|| json!({}));
        let dummy_after = new_val
            .map(|r| json!({ "world_partition": r }))
            .unwrap_or_else(|| json!({}));
        patch.extend(history::between(&dummy_before, &dummy_after));
        let diff = crate::changes::between(&dummy_before, &dummy_after);
        if let Some(d) = diff.get("world_partition") {
            changes.insert("world_partition".into(), d.clone());
        } else if diff.get("fields").is_some() {
            changed_fields.push("world_partition");
        }
    }
    if let Some(ref old_pt) = undo.previous_time_seconds {
        let old_val = old_pt.map(|v| to_sorted_value(&v));
        let new_val = after.previous_time_seconds.map(|v| to_sorted_value(&v));
        let dummy_before = old_val
            .map(|v| json!({ "previous_time_seconds": v }))
            .unwrap_or_else(|| json!({}));
        let dummy_after = new_val
            .map(|v| json!({ "previous_time_seconds": v }))
            .unwrap_or_else(|| json!({}));
        patch.extend(history::between(&dummy_before, &dummy_after));
        let diff = crate::changes::between(&dummy_before, &dummy_after);
        if let Some(d) = diff.get("previous_time_seconds") {
            changes.insert("previous_time_seconds".into(), d.clone());
        } else if diff.get("fields").is_some() {
            changed_fields.push("previous_time_seconds");
        }
    }
    diff_map!(
        "lod_assets",
        lod_assets,
        true,
        undo.was_empty_lod_assets,
        to_sorted_value
    );
    diff_map!(
        "geometry_caches",
        geometry_caches,
        true,
        undo.was_empty_geometry_caches,
        to_sorted_value
    );
    diff_map!(
        "nla_tracks",
        nla_tracks,
        true,
        undo.was_empty_nla_tracks,
        to_sorted_value
    );
    diff_map!(
        "ragdolls",
        ragdolls,
        true,
        undo.was_empty_ragdolls,
        to_sorted_value
    );
    diff_map!(
        "retarget_maps",
        retarget_maps,
        true,
        undo.was_empty_retarget_maps,
        to_sorted_value
    );
    diff_map!("rigs", rigs, true, undo.was_empty_rigs, to_sorted_value);
    diff_map!(
        "shape_keys",
        shape_keys,
        true,
        undo.was_empty_shape_keys,
        to_sorted_value
    );
    diff_map!(
        "skin_bindings",
        skin_bindings,
        true,
        undo.was_empty_skin_bindings,
        to_sorted_value
    );
    diff_map!(
        "terrains",
        terrains,
        true,
        undo.was_empty_terrains,
        to_sorted_value
    );
    diff_map!(
        "exclusion_shapes",
        exclusion_shapes,
        true,
        undo.was_empty_exclusion_shapes,
        to_sorted_value
    );
    diff_map!(
        "pcg_graphs",
        pcg_graphs,
        true,
        undo.was_empty_pcg_graphs,
        to_sorted_value
    );
    diff_map!(
        "waters",
        waters,
        true,
        undo.was_empty_waters,
        to_sorted_value
    );
    diff_map!("roads", roads, true, undo.was_empty_roads, to_sorted_value);
    if let Some(old_t) = undo.time_seconds {
        let old_val = to_sorted_value(&old_t);
        let new_val = to_sorted_value(&after.time_seconds);
        if !history::identical(&old_val, &new_val) {
            patch.push(Change {
                field: "time_seconds".into(),
                key: None,
                before: Some(old_val.clone()),
                after: Some(new_val.clone()),
            });
        }
        if old_val != new_val {
            changed_fields.push("time_seconds");
        }
    }

    if !changed_fields.is_empty() {
        changed_fields.sort_unstable();
        changes.insert("fields".into(), json!({ "changed": changed_fields }));
    }

    IncrementalPatch {
        patch,
        changes: Value::Object(changes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anim::{Channel, Extrapolation, Interpolation, Keyframe};
    use crate::game::{EndCondition, GameValue};
    use crate::mesh::MeshAsset;
    use crate::physics::{PhysicsBody, PhysicsBodyKind, PhysicsCollider, PhysicsShape};
    use crate::project::document;
    use crate::project::history::Step;
    use crate::scene::{Command, SelectionDomain, Transform};

    fn sample_mesh() -> MeshAsset {
        serde_json::from_value(json!({
            "vertices": {"a": [0.0, 0.0, 0.0], "b": [1.0, 0.0, 0.0], "c": [0.0, 1.0, 0.0]},
            "triangles": {"t": {
                "vertices": ["a", "b", "c"], "uv_layers": {}, "corner_normals": null, "material_slot": null
            }},
            "material_slots": []
        }))
        .unwrap()
    }

    fn assert_matches_oracle(before: &Scene, after: &Scene, undo: &SceneUndo) {
        let before_doc = document::of(before);
        let after_doc = document::of(after);
        let expected_changes = crate::changes::between(&before_doc, &after_doc);
        let expected_step = Step::new(
            1,
            "test.op",
            expected_changes.clone(),
            &before_doc,
            &after_doc,
        );
        let inc = build_patch(undo, after);
        let got_step = Step::from_patch(1, "test.op", inc.changes.clone(), inc.patch);
        assert_eq!(inc.changes, expected_changes, "changes mismatch");
        assert_eq!(
            serde_json::to_vec(&got_step).unwrap(),
            serde_json::to_vec(&expected_step).unwrap(),
            "step patch mismatch"
        );
        // Verify rollback restores `before` exactly.
        let mut rolled = after.clone();
        undo.rollback_tracked(&mut rolled);
        assert_eq!(rolled, *before, "rollback mismatch");
    }

    #[test]
    fn delta_build_patch_and_rollback_match_oracle_for_all_fields() {
        let mut base = Scene::default();
        base.annotations.push(Annotation {
            entity: None,
            position: [0.0, 0.0, 0.0],
            text: "old".into(),
        });
        base.authoring_context = Some(json!({"a": 1}));
        base.object_context = Some(json!({"states": {"e1": {"hidden": true}}}));
        base.render_settings = Some(RenderSettings::default());
        base.game
            .rules
            .variables
            .insert("score".into(), GameValue::Int(1));

        // 1. Add optional maps from empty, modify scalars & contexts, push annotation.
        let mut after = base.clone();
        let mut undo = SceneUndo::default();
        undo.record_entity(&after, "e1", false);
        after.entities.insert(
            "e1".into(),
            Entity {
                name: "e1".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Camera {
                    vertical_fov_degrees: 60.0,
                    near: 0.1,
                    far: 100.0,
                },
            },
        );
        undo.record_material(&after, "m1");
        after.materials.insert(
            "m1".into(),
            Material {
                base_color: [1.0, 0.0, 0.0, 1.0],
                roughness: 0.5,
                metallic: 0.0,
            },
        );
        undo.record_mesh_asset(&after, "mesh1");
        after
            .mesh_assets
            .insert("mesh1".into(), sample_mesh().into());
        undo.record_mesh_selection(&after, "mesh1");
        after.mesh_selections.insert(
            "mesh1".into(),
            BTreeMap::from([(
                "sel".into(),
                NamedSelection {
                    domain: SelectionDomain::Vertex,
                    ids: vec!["a".into()],
                },
            )]),
        );
        undo.record_collection(&after, "col1");
        after.collections.insert(
            "col1".into(),
            Collection {
                entities: BTreeSet::from(["e1".into()]),
                visible: true,
            },
        );
        undo.record_conflict(&after, "/entities/e1/transform/translation");
        after.conflicts.insert(
            "/entities/e1/transform/translation".into(),
            crate::merge::MergeConflict {
                path: "/entities/e1/transform/translation".into(),
                kind: crate::merge::ConflictKind::ModifyModify,
                base: json!([0.0, 0.0, 0.0]),
                ours: json!([1.0, 0.0, 0.0]),
                theirs: json!([2.0, 0.0, 0.0]),
            },
        );
        undo.record_door(&after, "d1");
        after.doors.insert(
            "d1".into(),
            Door {
                entity: "e1".into(),
                closed_rotation: [0.0, 0.0, 0.0, 1.0],
                open_rotation: [
                    0.0,
                    0.0,
                    std::f64::consts::FRAC_1_SQRT_2,
                    std::f64::consts::FRAC_1_SQRT_2,
                ],
                duration_seconds: 1.0,
                progress: 0.0,
                target_open: false,
                trigger_revision: 0,
            },
        );
        undo.record_physics_body(&after, "e1");
        after
            .physics_bodies
            .insert("e1".into(), PhysicsBody::new(PhysicsBodyKind::Dynamic));
        undo.record_physics_collider(&after, "e1");
        after.physics_colliders.insert(
            "e1".into(),
            PhysicsCollider {
                shape: PhysicsShape::Sphere { radius: 0.5 },
                position: [0.0; 3],
                rotation: [0.0, 0.0, 0.0, 1.0],
                friction: 0.5,
                restitution: 0.0,
                density: None,
                layers: 1,
                mask: u32::MAX,
                sensor: false,
            },
        );
        undo.record_active_camera(&after);
        after.active_camera = Some("e1".into());
        undo.record_time_seconds(&after);
        after.time_seconds = -0.0;
        undo.record_annotation_push(&after);
        after.annotations.push(Annotation {
            entity: Some("e1".into()),
            position: [1.0, 2.0, 3.0],
            text: "new".into(),
        });
        undo.annotations_orig_len.get_or_insert(1);
        undo.annotations_saved
            .insert(0, after.annotations[0].clone());
        after.annotations[0].text = "updated".into();
        undo.authoring_context = Some(after.authoring_context.clone());
        after.authoring_context = Some(json!(42));
        undo.record_object_context(&after);
        after.object_context = None;
        undo.render_settings = Some(after.render_settings.clone());
        after.render_settings = Some(RenderSettings {
            exposure: 1.5,
            ..RenderSettings::default()
        });
        undo.record_game(&after);
        after.game.rules.end_conditions.insert(
            "end".into(),
            EndCondition::MaxTicks {
                ticks: 10,
                outcome: "win".into(),
            },
        );
        // Actions & drivers.
        undo.was_empty_actions = Some(true);
        undo.actions.insert("act1".into(), None);
        after.actions.insert(
            "act1".into(),
            Action {
                fps: 30.0,
                start: 0.0,
                end: 1.0,
                loop_playback: false,
                events: Vec::new(),
                channels: BTreeMap::from([(
                    "/entities/e1/translation/0".into(),
                    Channel {
                        extrapolation: Extrapolation::Hold,
                        keys: vec![Keyframe {
                            time: 0.0,
                            value: 0.0,
                            interpolation: Interpolation::Linear,
                            in_tangent: None,
                            out_tangent: None,
                        }],
                    },
                )]),
            },
        );
        undo.was_empty_drivers = Some(true);
        undo.drivers
            .insert("/entities/e1/translation/1".into(), None);
        after.drivers.insert(
            "/entities/e1/translation/1".into(),
            Driver {
                expression: "1.0".into(),
                variables: BTreeMap::new(),
            },
        );
        assert_matches_oracle(&base, &after, &undo);

        // 2. Remove optional maps back to empty (covers non-empty -> empty branch).
        let before2 = after.clone();
        let mut after2 = before2.clone();
        let mut undo2 = SceneUndo::default();
        undo2.record_mesh_asset_removed(&after2, "mesh1");
        after2.mesh_assets.remove("mesh1");
        undo2.record_mesh_selection(&after2, "mesh1");
        after2.mesh_selections.remove("mesh1");
        undo2.record_collection(&after2, "col1");
        after2.collections.remove("col1");
        undo2.record_physics_body(&after2, "e1");
        after2.physics_bodies.remove("e1");
        undo2.record_physics_collider(&after2, "e1");
        after2.physics_colliders.remove("e1");
        undo2.was_empty_actions = Some(false);
        undo2
            .actions
            .insert("act1".into(), after2.actions.remove("act1"));
        undo2.was_empty_drivers = Some(false);
        undo2.drivers.insert(
            "/entities/e1/translation/1".into(),
            after2.drivers.remove("/entities/e1/translation/1"),
        );
        undo2.authoring_context = Some(after2.authoring_context.clone());
        after2.authoring_context = None;
        undo2.render_settings = Some(after2.render_settings.clone());
        after2.render_settings = None;
        undo2.record_game(&after2);
        after2.game = GameData::default();
        undo2.annotations_orig_len = Some(after2.annotations.len());
        undo2
            .annotations_saved
            .insert(1, after2.annotations.pop().unwrap());
        assert_matches_oracle(&before2, &after2, &undo2);

        // 3. Ensure full_backup rollback path works cleanly.
        let mut full = base.clone();
        let mut undo_full = SceneUndo::default();
        undo_full.record_time_seconds(&full);
        full.time_seconds = 5.0;
        undo_full.ensure_full_backup(&full);
        assert!(undo_full.delta.full);
        full.time_seconds = 99.0;
        undo_full.rollback(&mut full);
        assert_eq!(full, base);

        // 4. DeleteEntity tracked removes collections/physics/game/object_context cleanly.
        let mut del_scene = after.clone();
        del_scene.doors.clear();
        del_scene.active_camera = None;
        del_scene.annotations.clear();
        del_scene.actions.clear();
        del_scene.drivers.clear();
        del_scene
            .game
            .components
            .insert("e1".into(), crate::game::EntityGameComponents::default());
        del_scene.object_context = Some(json!({"states": {"e1": {"hidden": true}}}));
        let del_before = del_scene.clone();
        let mut del_undo = SceneUndo::default();
        Command::DeleteEntity { id: "e1".into() }
            .apply_tracked(&mut del_scene, &mut del_undo)
            .unwrap();
        assert_matches_oracle(&del_before, &del_scene, &del_undo);
    }

    #[test]
    fn incremental_validate_catches_every_error_class() {
        let mut scene = Scene::default();
        let mut undo = SceneUndo::default();
        // Wrong schema version.
        scene.schema_version = 9;
        assert!(validate(&scene, &undo.delta).is_err());
        scene.schema_version = 1;

        // Invalid time_seconds.
        undo.record_time_seconds(&scene);
        scene.time_seconds = -1.0;
        assert!(validate(&scene, &undo.step_delta).is_err());
        scene.time_seconds = 0.0;

        // Invalid render settings.
        undo.step_delta.clear();
        undo.step_delta.render_settings = true;
        scene.render_settings = Some(RenderSettings {
            exposure: 999.0,
            ..RenderSettings::default()
        });
        assert!(validate(&scene, &undo.step_delta).is_err());
        scene.render_settings = None;

        // Invalid mesh asset ID and removed mesh still referenced by selection/entity.
        let mut d = SceneDelta::default();
        d.touch_mesh_asset("bad id");
        scene
            .mesh_assets
            .insert("bad id".into(), sample_mesh().into());
        assert!(validate(&scene, &d).is_err());
        scene.mesh_assets.remove("bad id");

        scene.mesh_assets.insert("m".into(), sample_mesh().into());
        scene.mesh_selections.insert("m".into(), BTreeMap::new());
        let mut d = SceneDelta::default();
        d.remove_mesh_asset("m");
        scene.mesh_assets.remove("m");
        assert!(validate(&scene, &d).is_err());
        scene.mesh_selections.clear();

        scene.entities.insert(
            "ent".into(),
            Entity {
                name: "ent".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Mesh {
                    geometry: Geometry::Asset { id: "m".into() },
                    material: None,
                },
            },
        );
        assert!(validate(&scene, &d).is_err());
        scene.entities.clear();

        // Invalid selection name & missing mesh asset.
        scene.mesh_selections.insert(
            "missing".into(),
            BTreeMap::from([(
                "ok".into(),
                NamedSelection {
                    domain: SelectionDomain::Vertex,
                    ids: vec![],
                },
            )]),
        );
        let mut d = SceneDelta::default();
        d.touch_mesh_selection("missing");
        assert!(validate(&scene, &d).is_err());
        scene
            .mesh_assets
            .insert("missing".into(), sample_mesh().into());
        scene.mesh_selections.insert(
            "missing".into(),
            BTreeMap::from([(
                "bad id".into(),
                NamedSelection {
                    domain: SelectionDomain::Vertex,
                    ids: vec![],
                },
            )]),
        );
        assert!(validate(&scene, &d).is_err());
        scene.mesh_selections.clear();
        scene.mesh_assets.clear();

        // Invalid entity ID, bad transform, missing material, missing collection, bad camera, bad light.
        for (id, ent) in [
            (
                "bad id",
                Entity {
                    name: "x".into(),
                    parent: None,
                    transform: Transform::default(),
                    content: EntityKind::Empty,
                },
            ),
            (
                "e",
                Entity {
                    name: "x".into(),
                    parent: None,
                    transform: Transform {
                        translation: [f64::NAN, 0.0, 0.0],
                        ..Transform::default()
                    },
                    content: EntityKind::Empty,
                },
            ),
            (
                "e",
                Entity {
                    name: "x".into(),
                    parent: None,
                    transform: Transform::default(),
                    content: EntityKind::Instance {
                        collection: "nope".into(),
                    },
                },
            ),
            (
                "e",
                Entity {
                    name: "x".into(),
                    parent: None,
                    transform: Transform::default(),
                    content: EntityKind::Mesh {
                        geometry: Geometry::Cube {
                            size: [0.0, 1.0, 1.0],
                        },
                        material: None,
                    },
                },
            ),
            (
                "e",
                Entity {
                    name: "x".into(),
                    parent: None,
                    transform: Transform::default(),
                    content: EntityKind::Mesh {
                        geometry: Geometry::Plane { size: [1.0, 1.0] },
                        material: Some("nope".into()),
                    },
                },
            ),
            (
                "e",
                Entity {
                    name: "x".into(),
                    parent: None,
                    transform: Transform::default(),
                    content: EntityKind::Camera {
                        vertical_fov_degrees: 200.0,
                        near: 0.1,
                        far: 10.0,
                    },
                },
            ),
            (
                "e",
                Entity {
                    name: "x".into(),
                    parent: None,
                    transform: Transform::default(),
                    content: EntityKind::Light {
                        color: [-1.0, 0.0, 0.0],
                        intensity: 1.0,
                    },
                },
            ),
        ] {
            let mut s = Scene::default();
            s.entities.insert(id.into(), ent);
            let mut d = SceneDelta::default();
            d.touch_entity(id);
            assert!(validate(&s, &d).is_err(), "expected error for {id}");
        }

        // Invalid material & removed material referenced by entity.
        let mut s = Scene::default();
        s.materials.insert(
            "bad".into(),
            Material {
                base_color: [2.0, 0.0, 0.0, 1.0],
                roughness: 0.5,
                metallic: 0.0,
            },
        );
        let mut d = SceneDelta::default();
        d.touch_material("bad");
        assert!(validate(&s, &d).is_err());

        let mut s = Scene::default();
        s.entities.insert(
            "e".into(),
            Entity {
                name: "e".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Mesh {
                    geometry: Geometry::Cube {
                        size: [1.0, 1.0, 1.0],
                    },
                    material: Some("m".into()),
                },
            },
        );
        let mut d = SceneDelta::default();
        d.materials_removed.insert("m".into());
        assert!(validate(&s, &d).is_err());

        // Invalid collection ID & missing member.
        let mut s = Scene::default();
        s.collections.insert(
            "bad id".into(),
            Collection {
                entities: BTreeSet::new(),
                visible: true,
            },
        );
        let mut d = SceneDelta::default();
        d.touch_collection("bad id");
        assert!(validate(&s, &d).is_err());
        let mut s = Scene::default();
        s.collections.insert(
            "c".into(),
            Collection {
                entities: BTreeSet::from(["missing".into()]),
                visible: true,
            },
        );
        let mut d = SceneDelta::default();
        d.touch_collection("c");
        assert!(validate(&s, &d).is_err());

        // Invalid active camera & invalid door & invalid annotation.
        let s = Scene {
            active_camera: Some("missing".into()),
            ..Scene::default()
        };
        let d = SceneDelta {
            active_camera: true,
            ..SceneDelta::default()
        };
        assert!(validate(&s, &d).is_err());

        let mut s = Scene::default();
        s.doors.insert(
            "bad id".into(),
            Door {
                entity: "missing".into(),
                closed_rotation: [0.0, 0.0, 0.0, 1.0],
                open_rotation: [0.0, 0.0, 0.0, 1.0],
                duration_seconds: 1.0,
                progress: 0.0,
                target_open: false,
                trigger_revision: 0,
            },
        );
        let mut d = SceneDelta::default();
        d.touch_door("bad id");
        assert!(validate(&s, &d).is_err());

        let mut s = Scene::default();
        s.doors.insert(
            "d".into(),
            Door {
                entity: "missing".into(),
                closed_rotation: [0.0, 0.0, 0.0, 1.0],
                open_rotation: [0.0, 0.0, 0.0, 1.0],
                duration_seconds: 1.0,
                progress: 0.0,
                target_open: false,
                trigger_revision: 0,
            },
        );
        let mut d = SceneDelta::default();
        d.touch_door("d");
        assert!(validate(&s, &d).is_err());

        let mut s = Scene::default();
        s.annotations.push(Annotation {
            entity: Some("missing".into()),
            position: [0.0; 3],
            text: "hi".into(),
        });
        let mut d = SceneDelta::default();
        d.touch_annotation(0);
        assert!(validate(&s, &d).is_err());

        let mut s = Scene::default();
        s.annotations.push(Annotation {
            entity: None,
            position: [0.0; 3],
            text: "   ".into(),
        });
        let mut d = SceneDelta::default();
        d.touch_annotation(0);
        assert!(validate(&s, &d).is_err());
        let mut d2 = SceneDelta::default();
        d2.remove_entity("x");
        assert!(validate(&s, &d2).is_err());

        // Full fallback path.
        let s = Scene::default();
        let d = SceneDelta {
            full: true,
            ..SceneDelta::default()
        };
        assert!(validate(&s, &d).is_ok());

        // Rig, skin_binding, and previous_time_seconds delta tracking/validation/rollback.
        let mut s = Scene::default();
        s.mesh_assets.insert(
            "body".into(),
            MeshHandle::from(crate::mesh::MeshAsset::default()),
        );
        let mut u = SceneUndo::default();
        u.record_skin_binding(&s, "body");
        u.previous_time_seconds = Some(None);
        u.delta.previous_time_seconds = true;
        s.rigs.insert("hero".into(), RigData::default());
        u.delta.rigs.insert("hero".into());
        s.previous_time_seconds = Some(0.5);
        s.skin_bindings.insert(
            "body".into(),
            SkinBinding {
                rig: "hero".into(),
                method: crate::motion::SkinMethod::Linear,
                vertex_count: 0,
                topology_sha256: "0".repeat(64),
                inverse_bind: BTreeMap::new(),
            },
        );
        assert!(validate(&s, &u.delta).is_ok());
        let patch = build_patch(&u, &s);
        assert!(patch.changes.get("skin_bindings").is_some());
        assert!(
            patch
                .changes
                .pointer("/fields/changed")
                .and_then(|v| v.as_array())
                .is_some_and(|arr| arr.iter().any(|x| x == "previous_time_seconds"))
        );
        let mut bad_prev = s.clone();
        bad_prev.previous_time_seconds = Some(-1.0);
        assert!(validate(&bad_prev, &u.delta).is_err());
        let mut rm_d = SceneDelta::default();
        rm_d.remove_mesh_asset("body");
        assert!(validate(&s, &rm_d).is_err());
        u.rollback(&mut s);
        assert!(s.skin_bindings.is_empty());
        assert!(s.previous_time_seconds.is_none());

        // Character and ragdoll delta tracking, validation, patch, and rollback.
        let mut s = Scene::default();
        s.entities.insert(
            "hero".into(),
            Entity {
                name: "hero".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Empty,
            },
        );
        s.rigs.insert("hero_rig".into(), RigData::default());
        let mut u = SceneUndo::default();
        u.record_character(&s, "hero");
        u.record_ragdoll(&s, "hero_rig");
        s.characters
            .insert("hero".into(), CharacterConfig::default());
        let mut bones = BTreeMap::new();
        bones.insert(
            "hips".into(),
            crate::physics::RagdollBone {
                name: "hips".into(),
                parent: None,
                head: [0.0, 0.0, 1.0],
                tail: [0.0, 0.0, 1.2],
                radius: 0.04,
                length: 0.2,
                mass: 10.0,
                swing_degrees: 45.0,
                twist_degrees: 30.0,
            },
        );
        s.ragdolls.insert(
            "hero_rig".into(),
            RagdollData {
                rig: "hero_rig".into(),
                total_mass: 10.0,
                bones,
                merged_into: BTreeMap::new(),
            },
        );
        assert!(validate(&s, &u.delta).is_ok());
        let patch = build_patch(&u, &s);
        assert!(patch.changes.get("characters").is_some());
        assert!(patch.changes.get("ragdolls").is_some());
        // Invalid character and ragdoll variants caught by physics::validate.
        let mut bad_char = s.clone();
        bad_char.characters.get_mut("hero").unwrap().height = 0.2;
        assert!(validate(&bad_char, &u.delta).is_err());
        let mut bad_rag = s.clone();
        bad_rag.ragdolls.get_mut("hero_rig").unwrap().total_mass = 0.0;
        assert!(validate(&bad_rag, &u.delta).is_err());
        let mut bad_cap = s.clone();
        bad_cap
            .ragdolls
            .get_mut("hero_rig")
            .unwrap()
            .bones
            .get_mut("hips")
            .unwrap()
            .length = 0.05;
        assert!(validate(&bad_cap, &u.delta).is_err());
        let mut cyc_rag = s.clone();
        let rb = &mut cyc_rag.ragdolls.get_mut("hero_rig").unwrap().bones;
        rb.get_mut("hips").unwrap().parent = Some("chest".into());
        rb.insert(
            "chest".into(),
            crate::physics::RagdollBone {
                name: "chest".into(),
                parent: Some("hips".into()),
                head: [0.0, 0.0, 1.2],
                tail: [0.0, 0.0, 1.6],
                radius: 0.04,
                length: 0.4,
                mass: 10.0,
                swing_degrees: 45.0,
                twist_degrees: 30.0,
            },
        );
        assert!(validate(&cyc_rag, &u.delta).is_err());
        u.rollback(&mut s);
        assert!(s.characters.is_empty());
        assert!(s.ragdolls.is_empty());

        // Shape keys add, validate, remove, and missing mesh check.
        let mesh = sample_mesh();
        let topo = crate::shapekey::topology_sha256(&mesh);
        let handle = crate::shapekey::ShapeKeyDeltaHandle::from_data(
            3,
            &[crate::shapekey::SparseDelta {
                vertex: 0,
                delta: [0.0, 0.0, 0.1],
            }],
        )
        .unwrap();
        s.mesh_assets.insert("body".into(), mesh.into());
        let mut sk_undo = SceneUndo::default();
        let sk_before = s.clone();
        sk_undo.record_shape_keys(&s, "body");
        s.shape_keys.insert(
            "body".into(),
            MeshShapeKeys {
                basis_vertex_count: 3,
                topology_sha256: topo,
                keys: BTreeMap::from([(
                    "smile".into(),
                    crate::shapekey::ShapeKey {
                        asset: handle,
                        delta_count: 1,
                        value: 0.25,
                        min: 0.0,
                        max: 1.0,
                        muted: false,
                    },
                )]),
            },
        );
        assert!(validate(&s, &sk_undo.delta).is_ok());
        assert_matches_oracle(&sk_before, &s, &sk_undo);

        // Images add, validate, rollback, and oracle match.
        let img_handle = crate::image::ImageHandle::from_rgba8(1, 1, &[255, 0, 0, 255]).unwrap();
        let mut img_undo = SceneUndo::default();
        let img_before = s.clone();
        img_undo.record_image(&s, "wood");
        s.images.insert(
            "wood".into(),
            ImageAsset {
                asset: img_handle,
                width: 1,
                height: 1,
                color_space: crate::image::ImageColorSpace::Srgb,
            },
        );
        assert!(validate(&s, &img_undo.delta).is_ok());
        assert_matches_oracle(&img_before, &s, &img_undo);
        let mut rolled = s.clone();
        img_undo.rollback_tracked(&mut rolled);
        assert!(rolled.images.is_empty());

        // Removing mesh while shape_keys still present must fail validation.
        let mut rm_d = SceneDelta::default();
        rm_d.remove_mesh_asset("body");
        let mut s_missing = s.clone();
        s_missing.mesh_assets.remove("body");
        assert!(validate(&s_missing, &rm_d).is_err());
        s.time_seconds = -1.0;
        assert!(validate(&s, &d).is_err());

        // Entity kind swap checked against animations/drivers.
        let mut s = Scene::default();
        s.entities.insert(
            "e1".into(),
            Entity {
                name: "e1".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Empty,
            },
        );
        s.drivers.insert(
            "/entities/e1/intensity".into(),
            Driver {
                expression: "1".into(),
                variables: BTreeMap::new(),
            },
        );
        let mut d = SceneDelta::default();
        d.touch_entity("e1");
        assert!(validate(&s, &d).is_err());

        // Physics & game validation trigger cleanly when dirty.
        let mut s = Scene::default();
        s.physics_bodies
            .insert("missing".into(), PhysicsBody::new(PhysicsBodyKind::Static));
        let mut d = SceneDelta::default();
        d.physics_bodies.insert("missing".into());
        assert!(validate(&s, &d).is_err());

        let mut s = Scene::default();
        s.game
            .rules
            .variables
            .insert("bad id".into(), GameValue::Int(1));
        let d = SceneDelta {
            game: true,
            ..SceneDelta::default()
        };
        assert!(validate(&s, &d).is_err());

        // Trigger door-disagreeing check on entity transform edit, removed entity referencing door, and material removal with loaded mesh.
        let mut s = Scene::default();
        s.entities.insert(
            "e1".into(),
            Entity {
                name: "e1".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Empty,
            },
        );
        s.doors.insert(
            "d1".into(),
            Door {
                entity: "e1".into(),
                closed_rotation: [0.0, 0.0, 0.0, 1.0],
                open_rotation: [
                    0.0,
                    0.0,
                    std::f64::consts::FRAC_1_SQRT_2,
                    std::f64::consts::FRAC_1_SQRT_2,
                ],
                duration_seconds: 1.0,
                progress: 0.5,
                target_open: true,
                trigger_revision: 0,
            },
        );
        let mut d = SceneDelta::default();
        d.touch_entity("e1");
        assert!(validate(&s, &d).is_err());
        s.entities.remove("e1");
        let mut d = SceneDelta::default();
        d.remove_entity("e1");
        assert!(validate(&s, &d).is_err());

        let mut mesh = sample_mesh();
        mesh.material_slots.push(Some("mat".into()));
        let mut s = Scene::default();
        s.mesh_assets.insert("mesh1".into(), mesh.into());
        let mut d = SceneDelta::default();
        d.materials_removed.insert("mat".into());
        assert!(validate(&s, &d).is_err());

        // Missing entity on door when doors is dirty directly.
        let mut s = Scene::default();
        s.entities.insert(
            "ok".into(),
            Entity {
                name: "ok".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Empty,
            },
        );
        s.doors.insert(
            "d1".into(),
            Door {
                entity: "ok".into(),
                closed_rotation: [0.0, 0.0, 0.0, 1.0],
                open_rotation: [
                    0.0,
                    0.0,
                    std::f64::consts::FRAC_1_SQRT_2,
                    std::f64::consts::FRAC_1_SQRT_2,
                ],
                duration_seconds: 1.0,
                progress: 0.5,
                target_open: true,
                trigger_revision: 0,
            },
        );
        let mut d = SceneDelta::default();
        d.touch_door("d1");
        assert!(validate(&s, &d).is_err());

        // Parent cycle caught via entities_parent_changed.
        let mut s = Scene::default();
        s.entities.insert(
            "a".into(),
            Entity {
                name: "a".into(),
                parent: Some("b".into()),
                transform: Transform::default(),
                content: EntityKind::Empty,
            },
        );
        s.entities.insert(
            "b".into(),
            Entity {
                name: "b".into(),
                parent: Some("a".into()),
                transform: Transform::default(),
                content: EntityKind::Empty,
            },
        );
        let mut d = SceneDelta::default();
        d.touch_entity_parent("a");
        assert!(validate(&s, &d).is_err());
    }

    #[test]
    fn regression_review_310_instance_depth_and_driver_variable_validation() {
        // Creating an instance that exceeds MAX_INSTANCE_DEPTH touches only `delta.entities`.
        let depth = crate::evaluated::MAX_INSTANCE_DEPTH;
        let mut s = Scene::default();
        for i in 0..=depth {
            let cid = format!("c{i}");
            let mut members = BTreeSet::new();
            if i > 0 {
                let inst_id = format!("i{}", i - 1);
                s.entities.insert(
                    inst_id.clone(),
                    Entity {
                        name: inst_id.clone(),
                        parent: None,
                        transform: Transform::default(),
                        content: EntityKind::Instance {
                            collection: format!("c{}", i - 1),
                        },
                    },
                );
                members.insert(inst_id);
            }
            s.collections.insert(
                cid,
                Collection {
                    entities: members,
                    visible: true,
                },
            );
        }
        s.validate().unwrap();
        // Add an instance of the deepest collection (depth == MAX_INSTANCE_DEPTH -> rejected).
        s.entities.insert(
            "too_deep".into(),
            Entity {
                name: "too_deep".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Instance {
                    collection: format!("c{depth}"),
                },
            },
        );
        assert!(s.validate().is_err(), "oracle must reject deep instance");
        let mut d = SceneDelta::default();
        d.touch_entity("too_deep");
        assert!(
            validate(&s, &d).is_err(),
            "delta::validate must reject deep instance when only delta.entities is dirty"
        );

        // Changing entity kind of a driver variable target must run `anim::validate`.
        let mut s = Scene::default();
        s.entities.insert(
            "e1".into(),
            Entity {
                name: "e1".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Light {
                    color: [1.0, 1.0, 1.0],
                    intensity: 10.0,
                },
            },
        );
        s.entities.insert(
            "e2".into(),
            Entity {
                name: "e2".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Empty,
            },
        );
        s.drivers.insert(
            "/entities/e2/translation/0".into(),
            Driver {
                expression: "lit".into(),
                variables: BTreeMap::from([("lit".into(), "/entities/e1/intensity".into())]),
            },
        );
        s.validate().unwrap();
        s.entities.get_mut("e1").unwrap().content = EntityKind::Empty;
        assert!(
            s.validate().is_err(),
            "oracle must reject driver variable targeting non-light"
        );
        let mut d = SceneDelta::default();
        d.touch_entity("e1");
        assert!(
            validate(&s, &d).is_err(),
            "delta::validate must catch invalid driver.variables target when entity kind changes"
        );
    }
}
