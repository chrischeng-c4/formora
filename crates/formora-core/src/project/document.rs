//! `project.json`: the scene with the names of its meshes. Formora writes it in one form.
use super::{AssetId, MAX_DOCUMENT_BYTES, SCHEMA_VERSION};
use crate::error::{Code, Error};
use crate::json::{pointer, value_from_slice};
use crate::mesh::MeshHandle;
use crate::operation::Result;
use crate::project::history::{Change, Key};
use crate::scene::{Annotation, Scene};
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, Visitor};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

pub(crate) const NAME: &str = "project.json";
const MESHES: &str = "mesh_assets";

/// The document of a scene. It has the names of the meshes, so it reads none.
pub(crate) fn of(scene: &Scene) -> Value {
    let without_meshes = Scene {
        mesh_assets: BTreeMap::new(),
        ..scene.clone()
    };
    // Every key of a scene is text.
    let mut document = serde_json::to_value(without_meshes).expect("a scene is JSON");
    document["schema_version"] = json!(SCHEMA_VERSION);
    if !scene.mesh_assets.is_empty() {
        let name = |(id, mesh): (&String, &MeshHandle)| {
            (id.clone(), json!({ "asset": mesh.id().to_string() }))
        };
        let names: Map<_, _> = scene.mesh_assets.iter().map(name).collect();
        document[MESHES] = names.into();
    }
    // A feature of serde_json that any crate can turn on would keep another order.
    document.sort_all_objects();
    document
}

/// The one form of a document as text.
pub(crate) fn to_bytes(document: &Value) -> Result<Vec<u8>> {
    // Neither JSON values nor a Vec can fail.
    let mut bytes = serde_json::to_vec_pretty(document).expect("a JSON value serializes");
    bytes.push(b'\n');
    check_size(&bytes)?;
    Ok(bytes)
}

fn check_size(bytes: &[u8]) -> Result<()> {
    if bytes.len() as u64 > MAX_DOCUMENT_BYTES {
        return Err(too_large());
    }
    Ok(())
}

pub(super) fn too_large() -> Error {
    let message = format!("{NAME} has at most {MAX_DOCUMENT_BYTES} bytes");
    Error::new(Code::LimitExceeded, "", message)
}

fn corrupt(path: impl Into<String>, message: impl Into<String>) -> Error {
    Error::new(Code::ProjectCorrupt, path, message)
}

// ---- direct single-pass deserialization ----

enum RawVersion {
    U64(u64),
    Other,
}

impl<'de> serde::Deserialize<'de> for RawVersion {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct VersionVisitor;
        impl<'de> Visitor<'de> for VersionVisitor {
            type Value = RawVersion;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a schema version number")
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> {
                Ok(RawVersion::U64(v))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Self::Value, E> {
                if v >= 0 {
                    Ok(RawVersion::U64(v as u64))
                } else {
                    Ok(RawVersion::Other)
                }
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
                Ok(RawVersion::Other)
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> {
                Ok(RawVersion::Other)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> std::result::Result<Self::Value, E> {
                Ok(RawVersion::Other)
            }
            fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(RawVersion::Other)
            }
            fn visit_seq<A: de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while seq.next_element::<de::IgnoredAny>()?.is_some() {}
                Ok(RawVersion::Other)
            }
            fn visit_map<A: de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while map
                    .next_entry::<de::IgnoredAny, de::IgnoredAny>()?
                    .is_some()
                {}
                Ok(RawVersion::Other)
            }
        }
        deserializer.deserialize_any(VersionVisitor)
    }
}

struct StoredMeshAsset(AssetId);

impl<'de> serde::Deserialize<'de> for StoredMeshAsset {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct EntryVisitor;
        impl<'de> Visitor<'de> for EntryVisitor {
            type Value = StoredMeshAsset;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a mesh asset reference object with only field asset")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut asset: Option<String> = None;
                while let Some(key) = map.next_key::<String>()? {
                    if key != "asset" {
                        return Err(de::Error::custom("a mesh has only the field asset"));
                    }
                    if asset.is_some() {
                        return Err(de::Error::custom("duplicate JSON key: asset"));
                    }
                    asset = Some(map.next_value::<String>()?);
                }
                let text = asset.ok_or_else(|| de::Error::custom("missing asset field"))?;
                let id: AssetId = text
                    .parse()
                    .map_err(|e: Error| de::Error::custom(e.message))?;
                Ok(StoredMeshAsset(id))
            }
        }
        deserializer.deserialize_map(EntryVisitor)
    }
}

struct MeshAssetsSeed<'a> {
    folder: &'a Arc<Path>,
}

impl<'de> DeserializeSeed<'de> for MeshAssetsSeed<'_> {
    type Value = BTreeMap<String, MeshHandle>;

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        struct MeshesVisitor<'a>(&'a Arc<Path>);
        impl<'de> Visitor<'de> for MeshesVisitor<'_> {
            type Value = BTreeMap<String, MeshHandle>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map of mesh asset references")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut out = BTreeMap::new();
                while let Some(id) = map.next_key::<String>()? {
                    let entry: StoredMeshAsset = map.next_value()?;
                    let handle = MeshHandle::stored(Arc::clone(self.0), entry.0);
                    if out.insert(id.clone(), handle).is_some() {
                        return Err(de::Error::custom(format!("duplicate ID: {id}")));
                    }
                }
                Ok(out)
            }
        }
        deserializer.deserialize_map(MeshesVisitor(self.folder))
    }
}

struct UniqueMapSeed<T>(std::marker::PhantomData<T>);

impl<'de, T: serde::Deserialize<'de>> DeserializeSeed<'de> for UniqueMapSeed<T> {
    type Value = BTreeMap<String, T>;
    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        crate::scene::unique_map(deserializer)
    }
}

struct UniqueValueOptSeed;

impl<'de> DeserializeSeed<'de> for UniqueValueOptSeed {
    type Value = Option<Value>;
    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        crate::json::optional_unique_value(deserializer)
    }
}

struct ProjectSeed<'a> {
    folder: &'a Arc<Path>,
}

impl<'de> DeserializeSeed<'de> for ProjectSeed<'_> {
    type Value = (Scene, Option<RawVersion>);

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        struct ProjectVisitor<'a>(&'a Arc<Path>);
        impl<'de> Visitor<'de> for ProjectVisitor<'_> {
            type Value = (Scene, Option<RawVersion>);

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a project.json scene object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut scene = Scene::default();
                let mut version: Option<RawVersion> = None;
                let mut seen: u64 = 0;

                macro_rules! mark {
                    ($bit:expr, $key:expr) => {
                        if seen & (1_u64 << $bit) != 0 {
                            return Err(de::Error::custom(format!("duplicate JSON key: {}", $key)));
                        }
                        seen |= 1_u64 << $bit;
                    };
                }

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "schema_version" => {
                            mark!(0, "schema_version");
                            version = Some(map.next_value()?);
                        }
                        "revision" => {
                            mark!(1, "revision");
                            scene.revision = map.next_value()?;
                        }
                        "time_seconds" => {
                            mark!(2, "time_seconds");
                            scene.time_seconds = map.next_value()?;
                        }
                        "entities" => {
                            mark!(3, "entities");
                            scene.entities =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "materials" => {
                            mark!(4, "materials");
                            scene.materials =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        MESHES => {
                            mark!(5, MESHES);
                            scene.mesh_assets =
                                map.next_value_seed(MeshAssetsSeed { folder: self.0 })?;
                        }
                        "mesh_selections" => {
                            mark!(6, "mesh_selections");
                            scene.mesh_selections =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "collections" => {
                            mark!(7, "collections");
                            scene.collections =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "doors" => {
                            mark!(8, "doors");
                            scene.doors = map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "physics_bodies" => {
                            mark!(9, "physics_bodies");
                            scene.physics_bodies =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "physics_colliders" => {
                            mark!(10, "physics_colliders");
                            scene.physics_colliders =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "physics_joints" => {
                            mark!(11, "physics_joints");
                            scene.physics_joints =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "physics_fields" => {
                            mark!(12, "physics_fields");
                            scene.physics_fields =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "game" => {
                            mark!(13, "game");
                            scene.game = map.next_value()?;
                        }
                        "active_camera" => {
                            mark!(14, "active_camera");
                            scene.active_camera = map.next_value()?;
                        }
                        "annotations" => {
                            mark!(15, "annotations");
                            scene.annotations = map.next_value()?;
                        }
                        "authoring_context" => {
                            mark!(16, "authoring_context");
                            scene.authoring_context = map.next_value_seed(UniqueValueOptSeed)?;
                        }
                        "object_context" => {
                            mark!(17, "object_context");
                            scene.object_context = map.next_value_seed(UniqueValueOptSeed)?;
                        }
                        "render_settings" => {
                            mark!(18, "render_settings");
                            scene.render_settings = map.next_value()?;
                        }
                        "actions" => {
                            mark!(19, "actions");
                            scene.actions =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "drivers" => {
                            mark!(20, "drivers");
                            scene.drivers =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "shape_keys" => {
                            mark!(21, "shape_keys");
                            scene.shape_keys =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "images" => {
                            mark!(22, "images");
                            scene.images =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "textures" => {
                            mark!(34, "textures");
                            scene.textures =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "previous_time_seconds" => {
                            mark!(23, "previous_time_seconds");
                            scene.previous_time_seconds = map.next_value()?;
                        }
                        "rigs" => {
                            mark!(24, "rigs");
                            scene.rigs = map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "skin_bindings" => {
                            mark!(25, "skin_bindings");
                            scene.skin_bindings =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "characters" => {
                            mark!(26, "characters");
                            scene.characters =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "ragdolls" => {
                            mark!(27, "ragdolls");
                            scene.ragdolls =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "constraints" => {
                            mark!(28, "constraints");
                            scene.constraints =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "curves" => {
                            mark!(29, "curves");
                            scene.curves =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "modifiers" => {
                            mark!(30, "modifiers");
                            scene.modifiers =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "procedural_graphs" => {
                            mark!(31, "procedural_graphs");
                            scene.procedural_graphs =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "procedural_bindings" => {
                            mark!(32, "procedural_bindings");
                            scene.procedural_bindings =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "material_graphs" => {
                            mark!(33, "material_graphs");
                            scene.material_graphs =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "asset_libraries" => {
                            mark!(35, "asset_libraries");
                            scene.asset_libraries =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "asset_links" => {
                            mark!(36, "asset_links");
                            scene.asset_links =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "asset_tags" => {
                            mark!(37, "asset_tags");
                            scene.asset_tags =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "conflicts" => {
                            mark!(38, "conflicts");
                            scene.conflicts =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "budgets" => {
                            mark!(39, "budgets");
                            scene.budgets =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "sim_caches" => {
                            mark!(40, "sim_caches");
                            scene.sim_caches =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "terrains" => {
                            mark!(41, "terrains");
                            scene.terrains =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "exclusion_shapes" => {
                            mark!(42, "exclusion_shapes");
                            scene.exclusion_shapes =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "pcg_graphs" => {
                            mark!(43, "pcg_graphs");
                            scene.pcg_graphs =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "world_partition" => {
                            mark!(44, "world_partition");
                            scene.world_partition = map.next_value()?;
                        }
                        "multires" => {
                            mark!(45, "multires");
                            scene.multires =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "lights" => {
                            mark!(46, "lights");
                            scene.lights =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "environment" => {
                            mark!(47, "environment");
                            scene.environment = map.next_value()?;
                        }
                        "lightmaps" => {
                            mark!(48, "lightmaps");
                            scene.lightmaps =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "color_view" => {
                            mark!(49, "color_view");
                            scene.color_view = map.next_value()?;
                        }
                        "camera_lens" => {
                            mark!(50, "camera_lens");
                            scene.camera_lens =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "lod_assets" => {
                            mark!(51, "lod_assets");
                            scene.lod_assets =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "nla_tracks" => {
                            mark!(52, "nla_tracks");
                            scene.nla_tracks =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "anim_graphs" => {
                            mark!(53, "anim_graphs");
                            scene.anim_graphs =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "retarget_maps" => {
                            mark!(31, "retarget_maps");
                            scene.retarget_maps =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "particle_systems" => {
                            mark!(30, "particle_systems");
                            scene.particle_systems =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "fractures" => {
                            mark!(31, "fractures");
                            scene.fractures =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "cloth" => {
                            mark!(32, "cloth");
                            scene.cloth = map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "softbodies" => {
                            mark!(33, "softbodies");
                            scene.softbodies =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "gas_domains" => {
                            mark!(34, "gas_domains");
                            scene.gas_domains =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "liquid_domains" => {
                            mark!(35, "liquid_domains");
                            scene.liquid_domains =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "audio" => {
                            mark!(30, "audio");
                            scene.audio = map.next_value()?;
                        }
                        "sky" => {
                            mark!(60, "sky");
                            scene.sky = map.next_value()?;
                        }
                        "waters" => {
                            mark!(61, "waters");
                            scene.waters =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "roads" => {
                            mark!(62, "roads");
                            scene.roads = map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "sequences" => {
                            mark!(63, "sequences");
                            scene.sequences =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "composite_graphs" => {
                            mark!(64, "composite_graphs");
                            scene.composite_graphs =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "tracking_clips" => {
                            mark!(65, "tracking_clips");
                            scene.tracking_clips =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "masks" => {
                            mark!(66, "masks");
                            scene.masks =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "media_clips" => {
                            mark!(67, "media_clips");
                            scene.media_clips =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "edits" => {
                            mark!(68, "edits");
                            scene.edits = map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        }
                        "drawings" => {
                            mark!(69, "drawings");
                            scene.drawings =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "geometry_caches" => {
                            mark!(70, "geometry_caches");
                            scene.geometry_caches =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        }
                        "plugins" => {
                            mark!(71, "plugins");
                            scene.plugins =
                                map.next_value_seed(UniqueMapSeed(Default::default()))?;
                        other => {
                            return Err(de::Error::custom(format!("unknown field `{other}`")));
                        }
                    }
                }

                // Required fields that `Scene` does not default when deserialized normally.
                const REQUIRED: [(u64, &str); 7] = [
                    (1, "revision"),
                    (2, "time_seconds"),
                    (3, "entities"),
                    (4, "materials"),
                    (8, "doors"),
                    (14, "active_camera"),
                    (15, "annotations"),
                ];
                for (bit, name) in REQUIRED {
                    if seen & (1_u64 << bit) == 0 {
                        return Err(de::Error::custom(format!("missing field `{name}`")));
                    }
                }

                Ok((scene, version))
            }
        }
        deserializer.deserialize_map(ProjectVisitor(self.folder))
    }
}

/// The scene of a document that was read from the project at `folder`.
///
/// Deserializes directly into `Scene` in one pass without building a full `Value` DOM.
/// On any error, falls back to the DOM path so `schema.unsupported_version` priority and
/// exact `/mesh_assets/<id>/asset` paths remain identical to before.
pub(super) fn from_bytes(bytes: &[u8], folder: &Arc<Path>) -> Result<Scene> {
    let mut de = serde_json::Deserializer::from_slice(bytes);
    match (ProjectSeed { folder }).deserialize(&mut de) {
        Ok((mut scene, version)) if de.end().is_ok() => match version {
            Some(RawVersion::U64(v)) if v == u64::from(SCHEMA_VERSION) => {
                crate::shapekey::attach_folders(&mut scene, folder);
                crate::sculpt::attach_folders(&mut scene, folder);
                crate::image::attach_folders(&mut scene, folder);
                crate::texture::attach_folders(&mut scene, folder);
                crate::lod::attach_folders(&mut scene, folder);
                crate::geom_cache::attach_folders(&mut scene, folder);
                Ok(scene)
            }
            _ => fallback_from_bytes(bytes, folder),
        },
        _ => fallback_from_bytes(bytes, folder),
    }
}

fn fallback_from_bytes(bytes: &[u8], folder: &Arc<Path>) -> Result<Scene> {
    let document = value_from_slice(bytes)
        .map_err(|error| corrupt("", format!("{NAME} is not JSON: {error}")))?;
    to_scene(document, folder)
}

/// Accepts one schema version. Others can have any fields, so this comes before the rest.
pub(super) fn check_version(version: Option<&Value>, known: u32, path: &str) -> Result<()> {
    match version.map(Value::as_u64) {
        Some(Some(version)) if version == u64::from(known) => Ok(()),
        Some(Some(version)) => {
            let message = format!("the schema version is {version}, and this needs {known}");
            let error = Error::new(Code::SchemaUnsupportedVersion, path, message);
            if version > u64::from(SCHEMA_VERSION) {
                return Err(error.hint("a later version needs a later formora"));
            }
            Err(error)
        }
        _ => Err(corrupt(path, "schema_version is not a whole number")),
    }
}

/// The meshes are not read.
pub(crate) fn to_scene(mut document: Value, folder: &Arc<Path>) -> Result<Scene> {
    let Some(fields) = document.as_object_mut() else {
        return Err(corrupt("", format!("{NAME} is not a JSON object")));
    };
    check_version(fields.get("schema_version"), SCHEMA_VERSION, "")?;
    let meshes = fields.remove(MESHES);
    // In memory a scene has the version of the form that stands alone.
    fields.insert(
        "schema_version".into(),
        json!(Scene::default().schema_version),
    );
    let mut scene: Scene = serde_json::from_value(document)
        .map_err(|error| corrupt("", format!("{NAME} is not a scene document: {error}")))?;
    let place = format!("/{MESHES}");
    let meshes = match meshes {
        None => Map::new(),
        Some(Value::Object(meshes)) => meshes,
        Some(_) => return Err(corrupt(place, "this is not an object")),
    };
    for (id, mesh) in meshes {
        let place = pointer(&place, &id);
        let asset = match &mesh {
            Value::Object(fields) if fields.keys().all(|name| name == "asset") => &mesh["asset"],
            _ => return Err(corrupt(place, "a mesh has only the field asset")),
        };
        let asset: AssetId = asset
            .as_str()
            .unwrap_or_default()
            .parse()
            .map_err(|error| {
                let path = format!("{place}/asset");
                Error { path, ..error }
            })?;
        let mesh = MeshHandle::stored(Arc::clone(folder), asset);
        scene.mesh_assets.insert(id, mesh);
    }
    crate::shapekey::attach_folders(&mut scene, folder);
    crate::sculpt::attach_folders(&mut scene, folder);
    crate::image::attach_folders(&mut scene, folder);
    crate::texture::attach_folders(&mut scene, folder);
    crate::lod::attach_folders(&mut scene, folder);
    crate::geom_cache::attach_folders(&mut scene, folder);
    Ok(scene)
}

// ---- incremental canonical project.json byte splicer ----

/// Writes `value` in canonical 2-space pretty JSON, indented by `levels` extra 2-space steps.
fn write_indented_value(value: &Value, levels: usize, out: &mut Vec<u8>) {
    let raw = serde_json::to_vec_pretty(value).expect("a JSON value serializes");
    if levels == 0 {
        out.extend_from_slice(&raw);
        return;
    }
    let pad_len = levels * 2;
    let pad = b"        "; // up to 4 levels directly
    for (i, part) in raw.split(|&b| b == b'\n').enumerate() {
        if i > 0 {
            out.push(b'\n');
            let mut rem = pad_len;
            while rem > 0 {
                let chunk = rem.min(pad.len());
                out.extend_from_slice(&pad[..chunk]);
                rem -= chunk;
            }
        }
        out.extend_from_slice(part);
    }
}

fn write_json_key(key: &str, out: &mut Vec<u8>) {
    serde_json::to_writer(&mut *out, key).expect("key serializes");
}

fn write_top_field(field: &str, value: &Value, out: &mut Vec<u8>) {
    out.extend_from_slice(b"  ");
    write_json_key(field, out);
    out.extend_from_slice(b": ");
    write_indented_value(value, 1, out);
}

fn write_map_entry(key: &str, value: &Value, out: &mut Vec<u8>) {
    out.extend_from_slice(b"    ");
    write_json_key(key, out);
    out.extend_from_slice(b": ");
    write_indented_value(value, 2, out);
}

/// Parses a JSON string literal starting at `pos` (pointing at opening `"`).
/// Returns `(decoded_key, index_after_closing_quote)`.
fn parse_json_string(bytes: &[u8], pos: usize) -> Option<(String, usize)> {
    if bytes.get(pos) != Some(&b'"') {
        return None;
    }
    let mut i = pos + 1;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            escaped = true;
            i += 2;
            continue;
        }
        if b == b'"' {
            let end = i + 1;
            let text = if !escaped {
                std::str::from_utf8(&bytes[pos + 1..i]).ok()?.to_owned()
            } else {
                serde_json::from_slice::<String>(&bytes[pos..end]).ok()?
            };
            return Some((text, end));
        }
        i += 1;
    }
    None
}

/// Returns true if `field` is omitted by serde when its value is `{}`.
pub(crate) fn is_omittable_map(field: &str) -> bool {
    matches!(
        field,
        "actions"
            | "anim_graphs"
            | "asset_libraries"
            | "asset_links"
            | "asset_tags"
            | "budgets"
            | "camera_lens"
            | "audio"
            | "audio"
            | "camera_lens"
            | "characters"
            | "cloth"
            | "collections"
            | "conflicts"
            | "composite_graphs"
            | "constraints"
            | "curves"
            | "drawings"
            | "drivers"
            | "exclusion_shapes"
            | "fractures"
            | "edits"
            | "game"
            | "gas_domains"
            | "geometry_caches"
            | "images"
            | "lights"
            | "lod_assets"
            | "masks"
            | "material_graphs"
            | "media_clips"
            | "mesh_assets"
            | "mesh_selections"
            | "modifiers"
            | "multires"
            | "nla_tracks"
            | "pcg_graphs"
            | "liquid_domains"
            | "mesh_assets"
            | "mesh_selections"
            | "particle_systems"
            | "physics_bodies"
            | "physics_colliders"
            | "physics_fields"
            | "physics_joints"
            | "procedural_bindings"
            | "procedural_graphs"
            | "plugins"
            | "ragdolls"
            | "retarget_maps"
            | "rigs"
            | "roads"
            | "sequences"
            | "shape_keys"
            | "sim_caches"
            | "skin_bindings"
            | "terrains"
            | "textures"
            | "lightmaps"
            | "softbodies"
            | "waters"
            | "tracking_clips"
    )
}

/// Returns true if `field` is omitted by serde when its value is `null`.
pub(crate) fn is_omittable_opt(field: &str) -> bool {
    matches!(
        field,
        "authoring_context"
            | "color_view"
            | "environment"
            | "object_context"
            | "previous_time_seconds"
            | "render_settings"
            | "sky"
            | "world_partition"
    )
}

fn is_canonical_escape(bytes: &[u8], slash_pos: usize) -> Option<usize> {
    match *bytes.get(slash_pos + 1)? {
        b'"' | b'\\' | b'b' | b'f' | b'n' | b'r' | b't' => Some(slash_pos + 2),
        b'u' => {
            let hex = bytes.get(slash_pos + 2..slash_pos + 6)?;
            if hex[0] != b'0' || hex[1] != b'0' {
                return None;
            }
            let hex_digit = |b: u8| match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                _ => None,
            };
            let code = (hex_digit(hex[2])? << 4) | hex_digit(hex[3])?;
            // serde_json emits short escapes for \b, \f, \n, \r, \t and \u00xx for the rest < 0x20.
            if code >= 0x20 || matches!(code, 0x08 | 0x09 | 0x0a | 0x0c | 0x0d) {
                return None;
            }
            Some(slash_pos + 6)
        }
        _ => None,
    }
}

fn is_canonical_number(raw: &[u8]) -> bool {
    if raw.is_empty() {
        return false;
    }
    let unsigned = raw.strip_prefix(b"-").unwrap_or(raw);
    if unsigned.is_empty() || !unsigned[0].is_ascii_digit() {
        return false;
    }
    if raw.contains(&b'e') || raw.contains(&b'E') {
        let Ok(num) = serde_json::from_slice::<serde_json::Number>(raw) else {
            return false;
        };
        return serde_json::to_vec(&num).ok().as_deref() == Some(raw);
    }
    if let Some(dot) = raw.iter().position(|&b| b == b'.') {
        let frac = &raw[dot + 1..];
        if frac.is_empty() {
            return false;
        }
        // Leading zero check on integer part.
        if unsigned.len() > 1 && unsigned[0] == b'0' && unsigned[1].is_ascii_digit() {
            return false;
        }
        // Reject trailing zeros after decimal point except a single `.0`.
        if frac.len() > 1 && *frac.last().unwrap() == b'0' {
            return false;
        }
        true
    } else {
        // Plain integer: reject leading zeros and `-0`.
        if unsigned == b"0" {
            return raw == b"0";
        }
        unsigned[0] != b'0' && unsigned.iter().all(u8::is_ascii_digit)
    }
}

/// Compares two raw JSON string slices (including quotes) by their decoded UTF-8 bytes.
fn raw_key_gt(prev_raw: &[u8], cur_raw: &[u8], prev_esc: bool, cur_esc: bool) -> Option<bool> {
    if !prev_esc && !cur_esc {
        Some(cur_raw[1..cur_raw.len() - 1] > prev_raw[1..prev_raw.len() - 1])
    } else {
        let prev: String = serde_json::from_slice(prev_raw).ok()?;
        let cur: String = serde_json::from_slice(cur_raw).ok()?;
        Some(cur > prev)
    }
}

/// Skips one JSON value starting at `pos`, verifying canonical formatting along the way.
/// Returns the byte index immediately after the value.
fn skip_canonical_value(bytes: &[u8], pos: usize, depth: usize) -> Option<usize> {
    let &first = bytes.get(pos)?;
    match first {
        b'"' => {
            let mut i = pos + 1;
            while i < bytes.len() {
                let b = bytes[i];
                if b == b'\\' {
                    i = is_canonical_escape(bytes, i)?;
                } else if b == b'"' {
                    return Some(i + 1);
                } else if b < 0x20 {
                    return None;
                } else {
                    i += 1;
                }
            }
            None
        }
        b'{' => {
            if bytes.get(pos + 1) == Some(&b'}') {
                return Some(pos + 2);
            }
            if bytes.get(pos + 1) != Some(&b'\n') {
                return None;
            }
            let mut i = pos + 2;
            let expected_indent = (depth + 1) * 2;
            let mut prev_key: Option<(usize, usize, bool)> = None;
            loop {
                for _ in 0..expected_indent {
                    if bytes.get(i) != Some(&b' ') {
                        return None;
                    }
                    i += 1;
                }
                if bytes.get(i) != Some(&b'"') {
                    return None;
                }
                let key_start = i;
                let mut key_esc = false;
                let mut k = key_start + 1;
                let key_end = loop {
                    let &b = bytes.get(k)?;
                    if b == b'\\' {
                        key_esc = true;
                        k = is_canonical_escape(bytes, k)?;
                    } else if b == b'"' {
                        break k + 1;
                    } else if b < 0x20 {
                        return None;
                    } else {
                        k += 1;
                    }
                };
                if let Some((ps, pe, pesc)) = prev_key {
                    if !raw_key_gt(&bytes[ps..pe], &bytes[key_start..key_end], pesc, key_esc)? {
                        return None;
                    }
                }
                prev_key = Some((key_start, key_end, key_esc));
                i = key_end;
                if bytes.get(i) != Some(&b':') || bytes.get(i + 1) != Some(&b' ') {
                    return None;
                }
                i += 2;
                i = skip_canonical_value(bytes, i, depth + 1)?;
                match bytes.get(i)? {
                    b',' => {
                        if bytes.get(i + 1) != Some(&b'\n') {
                            return None;
                        }
                        i += 2;
                    }
                    b'\n' => {
                        i += 1;
                        for _ in 0..(depth * 2) {
                            if bytes.get(i) != Some(&b' ') {
                                return None;
                            }
                            i += 1;
                        }
                        if bytes.get(i) != Some(&b'}') {
                            return None;
                        }
                        return Some(i + 1);
                    }
                    _ => return None,
                }
            }
        }
        b'[' => {
            if bytes.get(pos + 1) == Some(&b']') {
                return Some(pos + 2);
            }
            if bytes.get(pos + 1) != Some(&b'\n') {
                return None;
            }
            let mut i = pos + 2;
            let expected_indent = (depth + 1) * 2;
            loop {
                for _ in 0..expected_indent {
                    if bytes.get(i) != Some(&b' ') {
                        return None;
                    }
                    i += 1;
                }
                i = skip_canonical_value(bytes, i, depth + 1)?;
                match bytes.get(i)? {
                    b',' => {
                        if bytes.get(i + 1) != Some(&b'\n') {
                            return None;
                        }
                        i += 2;
                    }
                    b'\n' => {
                        i += 1;
                        for _ in 0..(depth * 2) {
                            if bytes.get(i) != Some(&b' ') {
                                return None;
                            }
                            i += 1;
                        }
                        if bytes.get(i) != Some(&b']') {
                            return None;
                        }
                        return Some(i + 1);
                    }
                    _ => return None,
                }
            }
        }
        b't' => bytes
            .get(pos..pos + 4)
            .filter(|s| *s == b"true")
            .map(|_| pos + 4),
        b'f' => bytes
            .get(pos..pos + 5)
            .filter(|s| *s == b"false")
            .map(|_| pos + 5),
        b'n' => bytes
            .get(pos..pos + 4)
            .filter(|s| *s == b"null")
            .map(|_| pos + 4),
        b'-' | b'0'..=b'9' => {
            let mut i = pos + 1;
            while i < bytes.len() {
                match bytes[i] {
                    b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-' => i += 1,
                    _ => break,
                }
            }
            is_canonical_number(&bytes[pos..i]).then_some(i)
        }
        _ => None,
    }
}

/// Applies `patch` and `new_revision` directly onto canonical `project.json` bytes.
///
/// Returns `None` if `old_bytes` is non-canonical or a patch shape cannot be spliced directly,
/// signaling the caller to fall back to `to_bytes(&of(after))`.
pub(super) fn patch_bytes(
    old_bytes: &[u8],
    patch: &[Change],
    new_revision: u64,
) -> Option<Result<Vec<u8>>> {
    if !old_bytes.starts_with(b"{\n  \"") || !old_bytes.ends_with(b"\n}\n") {
        return None;
    }

    // Group patch changes by top-level field name in sorted order.
    let mut grouped: BTreeMap<&str, Vec<&Change>> = BTreeMap::new();
    for ch in patch {
        if ch.field == "revision" {
            continue;
        }
        grouped.entry(ch.field.as_str()).or_default().push(ch);
    }
    let rev_val = Value::from(new_revision);
    let mut pending = grouped.into_iter().peekable();
    let mut rev_done = false;

    let mut out = Vec::with_capacity(old_bytes.len() + 256);
    out.extend_from_slice(b"{\n");
    let mut emitted_field = false;
    let mut prev_top_key: Option<String> = None;

    let mut push_field_sep = |out: &mut Vec<u8>| {
        if emitted_field {
            out.extend_from_slice(b",\n");
        }
        emitted_field = true;
    };

    let mut i = 2; // right after "{\n"
    let mut finished_old = false;
    while !finished_old {
        if old_bytes.get(i..i + 2) != Some(b"  ") || old_bytes.get(i + 2) != Some(&b'"') {
            return None;
        }
        let (key, key_end) = parse_json_string(old_bytes, i + 2)?;
        if let Some(prev) = &prev_top_key {
            if key <= *prev {
                return None; // unsorted or duplicate top-level key
            }
        }
        if old_bytes.get(key_end..key_end + 2) != Some(b": ") {
            return None;
        }
        let val_start = key_end + 2;
        let val_end = skip_canonical_value(old_bytes, val_start, 1)?;
        let val_slice = &old_bytes[val_start..val_end];
        if (is_omittable_map(&key) && val_slice == b"{}")
            || (is_omittable_opt(&key) && val_slice == b"null")
        {
            return None;
        }
        let next_i = match old_bytes.get(val_end)? {
            b',' => {
                if old_bytes.get(val_end + 1) != Some(&b'\n') {
                    return None;
                }
                val_end + 2
            }
            b'\n' => {
                if old_bytes.get(val_end + 1..val_end + 3) != Some(b"}\n")
                    || val_end + 3 != old_bytes.len()
                {
                    return None;
                }
                finished_old = true;
                val_end + 3
            }
            _ => return None,
        };

        // Emit any newly inserted top-level fields that sort strictly before `key`.
        while let Some(&(pfield, _)) = pending.peek() {
            if pfield < key.as_str() {
                let (pfield, changes) = pending.next().unwrap();
                let [only] = changes.as_slice() else {
                    return None;
                };
                if only.key.is_some() || only.before.is_some() {
                    return None;
                }
                if let Some(after_val) = &only.after {
                    push_field_sep(&mut out);
                    write_top_field(pfield, after_val, &mut out);
                }
            } else {
                break;
            }
        }

        if key == "revision" {
            push_field_sep(&mut out);
            write_top_field("revision", &rev_val, &mut out);
            rev_done = true;
        } else if let Some(&(pfield, _)) = pending.peek() {
            if pfield == key.as_str() {
                let (_, changes) = pending.next().unwrap();
                if changes.iter().all(|c| c.key.is_none()) {
                    let [only] = changes.as_slice() else {
                        return None;
                    };
                    if let Some(after_val) = &only.after {
                        push_field_sep(&mut out);
                        write_top_field(&key, after_val, &mut out);
                    }
                    // If `after` is None, omit the field completely.
                } else if changes.iter().all(|c| matches!(c.key, Some(Key::Name(_)))) {
                    let spliced = splice_map_field(&old_bytes[val_start..val_end], &changes)?;
                    push_field_sep(&mut out);
                    out.extend_from_slice(b"  ");
                    write_json_key(&key, &mut out);
                    out.extend_from_slice(b": ");
                    out.extend_from_slice(&spliced);
                } else if key == "annotations"
                    && changes.iter().all(|c| matches!(c.key, Some(Key::Index(_))))
                {
                    let mut list: Vec<Value> =
                        serde_json::from_slice(&old_bytes[val_start..val_end]).ok()?;
                    for ch in changes {
                        let Some(Key::Index(idx)) = ch.key else {
                            return None;
                        };
                        match (&ch.before, &ch.after) {
                            (Some(_), Some(to)) if idx < list.len() => list[idx] = to.clone(),
                            (None, Some(to)) if idx == list.len() => list.push(to.clone()),
                            (Some(_), None) if idx + 1 == list.len() => list.truncate(idx),
                            _ => return None,
                        }
                    }
                    let _: Vec<Annotation> =
                        serde_json::from_value(Value::Array(list.clone())).ok()?;
                    push_field_sep(&mut out);
                    write_top_field(&key, &Value::Array(list), &mut out);
                } else {
                    return None;
                }
            } else {
                push_field_sep(&mut out);
                out.extend_from_slice(&old_bytes[i..val_end]);
            }
        } else {
            push_field_sep(&mut out);
            out.extend_from_slice(&old_bytes[i..val_end]);
        }

        prev_top_key = Some(key);
        i = next_i;
    }

    // Emit any newly inserted top-level fields that sort after the last existing field.
    for (pfield, changes) in pending {
        let [only] = changes.as_slice() else {
            return None;
        };
        if only.key.is_some() || only.before.is_some() {
            return None;
        }
        if let Some(after_val) = &only.after {
            push_field_sep(&mut out);
            write_top_field(pfield, after_val, &mut out);
        }
    }

    if !rev_done {
        return None;
    }
    out.extend_from_slice(b"\n}\n");
    Some(check_size(&out).map(|()| out))
}

/// Splices keyed map changes directly onto a canonical top-level map object slice (`{...}`).
fn splice_map_field(old_map: &[u8], changes: &[&Change]) -> Option<Vec<u8>> {
    let mut ops: Vec<(&str, &Change)> = Vec::with_capacity(changes.len());
    for ch in changes {
        let Some(Key::Name(ref name)) = ch.key else {
            return None;
        };
        ops.push((name.as_str(), ch));
    }
    ops.sort_unstable_by_key(|(name, _)| *name);
    let mut pending = ops.into_iter().peekable();

    let mut out = Vec::with_capacity(old_map.len() + 256);
    if old_map == b"{}" {
        let mut entries = Vec::new();
        for (name, ch) in pending {
            if let Some(after_val) = &ch.after {
                entries.push((name, after_val));
            }
        }
        if entries.is_empty() {
            return Some(b"{}".to_vec());
        }
        out.extend_from_slice(b"{\n");
        for (idx, (name, val)) in entries.into_iter().enumerate() {
            if idx > 0 {
                out.extend_from_slice(b",\n");
            }
            write_map_entry(name, val, &mut out);
        }
        out.extend_from_slice(b"\n  }");
        return Some(out);
    }

    if !old_map.starts_with(b"{\n") || !old_map.ends_with(b"\n  }") {
        return None;
    }

    out.extend_from_slice(b"{\n");
    let mut emitted_entry = false;
    let mut prev_key: Option<String> = None;
    let mut i = 2; // right after "{\n"
    let mut finished = false;
    while !finished {
        if old_map.get(i..i + 4) != Some(b"    ") || old_map.get(i + 4) != Some(&b'"') {
            return None;
        }
        let (key, key_end) = parse_json_string(old_map, i + 4)?;
        if let Some(prev) = &prev_key {
            if key <= *prev {
                return None;
            }
        }
        if old_map.get(key_end..key_end + 2) != Some(b": ") {
            return None;
        }
        let val_start = key_end + 2;
        let val_end = skip_canonical_value(old_map, val_start, 2)?;
        let next_i = match old_map.get(val_end)? {
            b',' => {
                if old_map.get(val_end + 1) != Some(&b'\n') {
                    return None;
                }
                val_end + 2
            }
            b'\n' => {
                if old_map.get(val_end + 1..val_end + 4) != Some(b"  }")
                    || val_end + 4 != old_map.len()
                {
                    return None;
                }
                finished = true;
                val_end + 4
            }
            _ => return None,
        };

        while let Some(&(pkey, _)) = pending.peek() {
            if pkey < key.as_str() {
                let (pkey, ch) = pending.next().unwrap();
                if ch.before.is_some() {
                    return None;
                }
                if let Some(after_val) = &ch.after {
                    if emitted_entry {
                        out.extend_from_slice(b",\n");
                    }
                    emitted_entry = true;
                    write_map_entry(pkey, after_val, &mut out);
                }
            } else {
                break;
            }
        }

        if let Some(&(pkey, _)) = pending.peek() {
            if pkey == key.as_str() {
                let (_, ch) = pending.next().unwrap();
                if let Some(after_val) = &ch.after {
                    if emitted_entry {
                        out.extend_from_slice(b",\n");
                    }
                    emitted_entry = true;
                    write_map_entry(&key, after_val, &mut out);
                }
            } else {
                if emitted_entry {
                    out.extend_from_slice(b",\n");
                }
                emitted_entry = true;
                out.extend_from_slice(&old_map[i..val_end]);
            }
        } else {
            if emitted_entry {
                out.extend_from_slice(b",\n");
            }
            emitted_entry = true;
            out.extend_from_slice(&old_map[i..val_end]);
        }

        prev_key = Some(key);
        i = next_i;
    }

    for (pkey, ch) in pending {
        if ch.before.is_some() {
            return None;
        }
        if let Some(after_val) = &ch.after {
            if emitted_entry {
                out.extend_from_slice(b",\n");
            }
            emitted_entry = true;
            write_map_entry(pkey, after_val, &mut out);
        }
    }

    if !emitted_entry {
        return Some(b"{}".to_vec());
    }
    out.extend_from_slice(b"\n  }");
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::history::Step;

    fn folder_arc() -> Arc<Path> {
        Path::new("/tmp/formora-doc-test").into()
    }

    #[test]
    fn from_bytes_handles_all_fields_and_error_fallbacks() {
        let hash = "a".repeat(64);
        let full = json!({
            "schema_version": 2,
            "revision": 7,
            "time_seconds": 1.25,
            "entities": {},
            "materials": {},
            "mesh_assets": { "m": { "asset": hash } },
            "mesh_selections": {},
            "collections": {},
            "doors": {},
            "physics_bodies": {},
            "physics_colliders": {},
            "physics_joints": {},
            "physics_fields": {},
            "game": {},
            "active_camera": null,
            "annotations": [],
            "authoring_context": {"x": 1},
            "object_context": {"y": 2},
            "render_settings": {"quality": "high", "exposure": 0.5, "ssao": true, "shadows": false},
            "actions": {},
            "characters": {},
            "drivers": {},
            "ragdolls": {}
        });
        let bytes = to_bytes(&full).unwrap();
        let scene = from_bytes(&bytes, &folder_arc()).unwrap();
        assert_eq!(scene.revision, 7);
        assert!(scene.mesh_assets.contains_key("m"));
        assert!(scene.authoring_context.is_some());
        assert!(scene.object_context.is_some());
        assert!(scene.render_settings.is_some());

        // Unsupported version takes priority even if later/earlier fields are invalid.
        for bad_ver in [
            json!(3),
            json!(1),
            json!(-2),
            json!(2.5),
            json!(true),
            json!("2"),
            json!(null),
            json!([]),
            json!({}),
        ] {
            let mut doc = full.clone();
            doc["schema_version"] = bad_ver.clone();
            let err = from_bytes(&serde_json::to_vec(&doc).unwrap(), &folder_arc()).unwrap_err();
            let expected = if bad_ver.as_u64().is_some() {
                Code::SchemaUnsupportedVersion
            } else {
                Code::ProjectCorrupt
            };
            assert_eq!(err.code, expected, "version={bad_ver}");
        }

        // Trailing garbage, duplicate key, unknown field, missing required field.
        let mut trailing = bytes.clone();
        trailing.extend_from_slice(b" garbage");
        assert_eq!(
            from_bytes(&trailing, &folder_arc()).unwrap_err().code,
            Code::ProjectCorrupt
        );

        let dup_top = br#"{"schema_version":2,"revision":0,"revision":1,"time_seconds":0,"entities":{},"materials":{},"doors":{},"active_camera":null,"annotations":[]}"#;
        assert_eq!(
            from_bytes(dup_top, &folder_arc()).unwrap_err().code,
            Code::ProjectCorrupt
        );

        let unknown = br#"{"schema_version":2,"revision":0,"time_seconds":0,"entities":{},"materials":{},"doors":{},"active_camera":null,"annotations":[],"bogus":1}"#;
        assert_eq!(
            from_bytes(unknown, &folder_arc()).unwrap_err().code,
            Code::ProjectCorrupt
        );

        let missing_req = br#"{"schema_version":2,"revision":0}"#;
        assert_eq!(
            from_bytes(missing_req, &folder_arc()).unwrap_err().code,
            Code::ProjectCorrupt
        );

        // Mesh asset validation: extra field, duplicate asset key, missing asset, dup id, bad id.
        for bad_mesh in [
            r#"{"asset":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","extra":1}"#,
            r#"{"asset":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","asset":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}"#,
            r#"{}"#,
            r#"{"asset":"not-a-hash"}"#,
        ] {
            let doc = format!(
                r#"{{"schema_version":2,"revision":0,"time_seconds":0,"entities":{{}},"materials":{{}},"mesh_assets":{{"m":{bad_mesh}}},"doors":{{}},"active_camera":null,"annotations":[]}}"#
            );
            assert_eq!(
                from_bytes(doc.as_bytes(), &folder_arc()).unwrap_err().code,
                Code::ProjectCorrupt,
                "{bad_mesh}"
            );
        }

        let dup_mesh = format!(
            r#"{{"schema_version":2,"revision":0,"time_seconds":0,"entities":{{}},"materials":{{}},"mesh_assets":{{"m":{{"asset":"{hash}"}},"m":{{"asset":"{hash}"}}}},"doors":{{}},"active_camera":null,"annotations":[]}}"#
        );
        assert_eq!(
            from_bytes(dup_mesh.as_bytes(), &folder_arc())
                .unwrap_err()
                .code,
            Code::ProjectCorrupt
        );
    }

    #[test]
    fn patch_bytes_matches_full_serialization_and_rejects_non_canonical() {
        let base_doc = json!({
            "active_camera": null,
            "annotations": [{"entity": null, "position": [0.0, 0.0, 0.0], "text": "a\nb"}],
            "doors": {},
            "entities": {
                "b": {"content": {"kind": "empty"}, "name": "b", "parent": null, "transform": {"rotation": [0.0, 0.0, 0.0, 1.0], "scale": [1.0, 1.0, 1.0], "translation": [0.0, -0.0, 1.0]}},
                "\"z\"\n": {"content": {"kind": "empty"}, "name": "z", "parent": null, "transform": {"rotation": [0.0, 0.0, 0.0, 1.0], "scale": [1.0, 1.0, 1.0], "translation": [2.0, 3.0, 4.0]}}
            },
            "materials": {},
            "revision": 1,
            "schema_version": 2,
            "time_seconds": 0.0
        });
        let base_bytes = to_bytes(&base_doc).unwrap();

        // Case 1: insert top-level before first, replace/insert/remove map entries, modify annotations, update revision.
        let mut after_doc = base_doc.clone();
        after_doc["actions"] = json!({"a1": {"fps": 30.0}});
        after_doc["authoring_context"] = json!({"note": true});
        after_doc["annotations"]
            .as_array_mut()
            .unwrap()
            .push(json!({"entity": null, "position": [1.0, 2.0, 3.0], "text": "second"}));
        after_doc["annotations"][0]["text"] = json!("edited");
        after_doc["entities"]["a"] = json!({"content": {"kind": "empty"}, "name": "a", "parent": null, "transform": {"rotation": [0.0, 0.0, 0.0, 1.0], "scale": [1.0, 1.0, 1.0], "translation": [0.0, 0.0, 0.0]}});
        after_doc["entities"]["b"]["transform"]["translation"][0] = json!(9.0);
        after_doc["entities"]["z_last"] = json!({"content": {"kind": "empty"}, "name": "z_last", "parent": null, "transform": {"rotation": [0.0, 0.0, 0.0, 1.0], "scale": [1.0, 1.0, 1.0], "translation": [5.0, 6.0, 7.0]}});
        after_doc["entities"]
            .as_object_mut()
            .unwrap()
            .remove("\"z\"\n");
        after_doc["materials"]["mat1"] =
            json!({"base_color": [1.0, 0.0, 0.0, 1.0], "metallic": 0.0, "roughness": 0.5});
        after_doc["time_seconds"] = json!(2.5);
        after_doc["zzz_tail"] = json!(1);
        after_doc["revision"] = json!(2);
        after_doc.sort_all_objects();

        let step = Step::new(2, "test", json!({}), &base_doc, &after_doc);
        let spliced = patch_bytes(&base_bytes, &step_patch(&step), 2)
            .expect("canonical splice")
            .unwrap();
        let expected = to_bytes(&after_doc).unwrap();
        assert_eq!(
            String::from_utf8(spliced).unwrap(),
            String::from_utf8(expected).unwrap()
        );

        // Case 2: remove top-level fields and empty out maps.
        let mut back_doc = base_doc.clone();
        back_doc["entities"] = json!({});
        back_doc["revision"] = json!(3);
        back_doc.sort_all_objects();
        let step2 = Step::new(3, "test", json!({}), &after_doc, &back_doc);
        let spliced2 = patch_bytes(&to_bytes(&after_doc).unwrap(), &step_patch(&step2), 3)
            .expect("canonical splice back")
            .unwrap();
        assert_eq!(
            String::from_utf8(spliced2).unwrap(),
            String::from_utf8(to_bytes(&back_doc).unwrap()).unwrap()
        );

        // Case 3: non-canonical inputs return None.
        let compact = serde_json::to_vec(&base_doc).unwrap();
        assert!(patch_bytes(&compact, &[], 2).is_none());
        let crlf = String::from_utf8(base_bytes.clone())
            .unwrap()
            .replace('\n', "\r\n");
        assert!(patch_bytes(crlf.as_bytes(), &[], 2).is_none());
        let bad_indent = b"{\n \"revision\": 1\n}\n";
        assert!(patch_bytes(bad_indent, &[], 2).is_none());
        let unsorted_top = b"{\n  \"z\": 1,\n  \"a\": 2,\n  \"revision\": 1\n}\n";
        assert!(patch_bytes(unsorted_top, &[], 2).is_none());
        let no_rev = b"{\n  \"a\": 1\n}\n";
        assert!(patch_bytes(no_rev, &[], 2).is_none());
        let bad_colon = b"{\n  \"revision\":1\n}\n";
        assert!(patch_bytes(bad_colon, &[], 2).is_none());
        let bad_comma = b"{\n  \"a\": 1, \"revision\": 1\n}\n";
        assert!(patch_bytes(bad_comma, &[], 2).is_none());
        let bad_obj_inner = b"{\n  \"entities\": { \"a\": 1 },\n  \"revision\": 1\n}\n";
        assert!(patch_bytes(bad_obj_inner, &[], 2).is_none());
        let bad_arr_inner = b"{\n  \"annotations\": [ 1 ],\n  \"revision\": 1\n}\n";
        assert!(patch_bytes(bad_arr_inner, &[], 2).is_none());
        let bad_ctrl = b"{\n  \"a\": \"x\ny\",\n  \"revision\": 1\n}\n";
        assert!(patch_bytes(bad_ctrl, &[], 2).is_none());
        let unsorted_map =
            b"{\n  \"entities\": {\n    \"z\": {},\n    \"a\": {}\n  },\n  \"revision\": 1\n}\n";
        let touch_entity = vec![Change {
            field: "entities".into(),
            key: Some(Key::Name("m".into())),
            before: None,
            after: Some(json!({})),
        }];
        assert!(patch_bytes(unsorted_map, &touch_entity, 2).is_none());
        let bad_map_entry = vec![Change {
            field: "entities".into(),
            key: Some(Key::Name("ghost".into())),
            before: Some(json!({})),
            after: Some(json!({"x": 1})),
        }];
        assert!(patch_bytes(&base_bytes, &bad_map_entry, 2).is_none());
        let bad_top_insert = vec![Change {
            field: "aaa".into(),
            key: None,
            before: Some(json!(1)),
            after: Some(json!(2)),
        }];
        assert!(patch_bytes(&base_bytes, &bad_top_insert, 2).is_none());

        // Exercise write_indented_value with 0 levels and >4 levels.
        let mut buf = Vec::new();
        write_indented_value(&json!({"k": [1, 2]}), 0, &mut buf);
        assert!(buf.starts_with(b"{"));
        let mut buf2 = Vec::new();
        write_indented_value(&json!({"k": [1, 2]}), 5, &mut buf2);
        assert!(String::from_utf8(buf2).unwrap().contains("\n          "));
        // Exercise parse_json_string / skip_canonical_value boundary errors.
        assert!(parse_json_string(b"nope", 0).is_none());
        assert!(parse_json_string(b"\"unterminated", 0).is_none());
        assert!(skip_canonical_value(b"", 0, 1).is_none());
        assert!(skip_canonical_value(b"?", 0, 1).is_none());
        assert!(skip_canonical_value(b"\"unterminated", 0, 1).is_none());
        // RawVersion handles array/object/negative/bool/str/float without failing fast-path.
        let _ = from_bytes(br#"{"schema_version":[1,2],"revision":0,"time_seconds":0,"entities":{},"materials":{},"doors":{},"active_camera":null,"annotations":[]}"#, &folder_arc());
        let _ = from_bytes(br#"{"schema_version":{"a":1},"revision":0,"time_seconds":0,"entities":{},"materials":{},"doors":{},"active_camera":null,"annotations":[]}"#, &folder_arc());
        // Splice into empty map and remove last entry leaving {}.
        let empty_ent_doc = json!({
            "active_camera": null,
            "annotations": [],
            "doors": {},
            "entities": {},
            "materials": {},
            "revision": 1,
            "schema_version": 2,
            "time_seconds": 0.0
        });
        let empty_bytes = to_bytes(&empty_ent_doc).unwrap();
        let add_one = vec![Change {
            field: "entities".into(),
            key: Some(Key::Name("e1".into())),
            before: None,
            after: Some(json!({"name": "e1"})),
        }];
        let with_one = patch_bytes(&empty_bytes, &add_one, 2).unwrap().unwrap();
        assert!(
            String::from_utf8(with_one.clone())
                .unwrap()
                .contains("\"e1\"")
        );
        let rem_one = vec![Change {
            field: "entities".into(),
            key: Some(Key::Name("e1".into())),
            before: Some(json!({"name": "e1"})),
            after: None,
        }];
        let back_empty = patch_bytes(&with_one, &rem_one, 3).unwrap().unwrap();
        assert!(
            String::from_utf8(back_empty)
                .unwrap()
                .contains("\"entities\": {}")
        );
        // Invalid annotation index returns None.
        let bad_ann = vec![Change {
            field: "annotations".into(),
            key: Some(Key::Index(99)),
            before: None,
            after: Some(json!({"entity": null, "position": [0.0, 0.0, 0.0], "text": "x"})),
        }];
        assert!(patch_bytes(&base_bytes, &bad_ann, 2).is_none());
        // Non-canonical trailing/escape/brace branches.
        assert!(skip_canonical_value(b"{\n  \"a\": 1\n}", 0, 1).is_none());
        assert!(skip_canonical_value(b"[\n  1\n]", 0, 1).is_none());
        assert!(skip_canonical_value(b"{\"a\":1}", 0, 0).is_none());
        assert!(skip_canonical_value(b"[1]", 0, 0).is_none());
        assert!(skip_canonical_value(b"{\n \"a\": 1\n}", 0, 0).is_none());
        assert!(skip_canonical_value(b"[\n 1\n]", 0, 0).is_none());
        assert!(skip_canonical_value(b"{\n  \"a\": 1,\n  \"b\": 2 }", 0, 0).is_none());
        assert!(skip_canonical_value(b"[\n  1, 2\n]", 0, 0).is_none());
        assert!(skip_canonical_value(b"{\n  \"a\":1\n}", 0, 0).is_none());
        assert!(skip_canonical_value(b"{\n  1: 1\n}", 0, 0).is_none());
    }

    fn step_patch(step: &Step) -> Vec<Change> {
        let v = serde_json::to_value(step).unwrap();
        serde_json::from_value(v["patch"].clone()).unwrap()
    }

    #[test]
    fn regression_review_310_patch_bytes_rejects_subtle_non_canonical() {
        let base_doc = json!({
            "active_camera": null,
            "annotations": [],
            "doors": {},
            "entities": {
                "a": {"content": {"kind": "empty"}, "name": "a", "parent": null, "transform": {"rotation": [0.0, 0.0, 0.0, 1.0], "scale": [1.0, 1.0, 1.0], "translation": [0.0, 0.0, 0.0]}}
            },
            "materials": {},
            "revision": 1,
            "schema_version": 2,
            "time_seconds": 0.0
        });
        let base_text = String::from_utf8(to_bytes(&base_doc).unwrap()).unwrap();
        let cases = [
            (
                "unsorted nested keys",
                base_text.replace(
                    "      \"name\": \"a\",\n      \"parent\": null,",
                    "      \"parent\": null,\n      \"name\": \"a\",",
                ),
            ),
            (
                "empty omittable collections",
                base_text.replace(
                    "  \"doors\": {},\n",
                    "  \"collections\": {},\n  \"doors\": {},\n",
                ),
            ),
            (
                "null omittable render_settings",
                base_text.replace(
                    "  \"revision\": 1,\n",
                    "  \"render_settings\": null,\n  \"revision\": 1,\n",
                ),
            ),
            ("trailing zero float 1.00", base_text.replace("1.0", "1.00")),
            (
                "uppercase exponent 1E2",
                base_text.replace("\"time_seconds\": 0.0", "\"time_seconds\": 1E2"),
            ),
            (
                "explicit plus exponent 1e+2",
                base_text.replace("\"time_seconds\": 0.0", "\"time_seconds\": 1e+2"),
            ),
            (
                "non-canonical \\u0061 escape",
                base_text.replace("\"name\": \"a\"", "\"name\": \"\\u0061\""),
            ),
            (
                "non-canonical integer -0",
                base_text.replace("\"revision\": 1", "\"revision\": 01"),
            ),
        ];
        for (label, text) in cases {
            assert_ne!(text, base_text, "test fixture unchanged for {label}");
            assert!(
                patch_bytes(text.as_bytes(), &[], 2).is_none(),
                "patch_bytes must reject {label}"
            );
        }

        // Cover `is_canonical_escape`, `is_canonical_number`, and `raw_key_gt` directly.
        assert!(is_canonical_escape(br"\n", 0).is_some());
        assert!(is_canonical_escape(br"\u0001", 0).is_some());
        assert!(is_canonical_escape(br"\u000a", 0).is_none());
        assert!(is_canonical_escape(br"\u0041", 0).is_none());
        assert!(is_canonical_escape(br"\u0100", 0).is_none());
        assert!(is_canonical_escape(br"\u000G", 0).is_none());
        assert!(is_canonical_escape(br"\x", 0).is_none());
        assert!(!is_canonical_number(b""));
        assert!(!is_canonical_number(b"-"));
        assert!(!is_canonical_number(b"-0"));
        assert!(!is_canonical_number(b"1."));
        assert!(!is_canonical_number(b"01.5"));
        assert!(!is_canonical_number(b"1e0"));
        assert!(is_canonical_number(b"0"));
        assert!(is_canonical_number(b"1.0"));
        assert!(is_canonical_number(b"-0.0"));
        assert!(is_canonical_number(b"5e-324"));
        let big = serde_json::to_vec(&json!(1e300)).unwrap();
        assert!(is_canonical_number(&big));
        assert_eq!(raw_key_gt(br#""a\nb""#, br#""b""#, true, false), Some(true));
        assert_eq!(
            raw_key_gt(br#""b""#, br#""a\nb""#, false, true),
            Some(false)
        );
    }
}
