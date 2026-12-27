//! Versioned scene data and transactional authoring commands.
use crate::anim::{Action, Driver};
use crate::anim_graph::{AnimGraph, NlaTrack};
use crate::audio::AudioData;
use crate::constraints::Constraint;
use crate::curve::Curve;
use crate::error::{Code, Error, did_you_mean, quoted, shortened};
use crate::game::GameData;
use crate::geom_cache::GeometryCacheDoc;
use crate::image::ImageAsset;
use crate::json::pointer;
use crate::lod::LodEntry;
use crate::material_graph::MaterialDef;
use crate::mesh::{MeshAsset, MeshHandle};
use crate::modifier::Modifier;
use crate::motion::{RigData, SkinBinding};
use crate::operation;
use crate::pcg::{ExclusionShapeDoc, PcgGraphDoc};
use crate::physics::{
    CharacterConfig, PhysicsBody, PhysicsCollider, PhysicsField, PhysicsJoint, RagdollData,
};
use crate::procedural::{ProceduralBinding, ProceduralGraph};
pub use crate::references::{ReferencedAssets, referenced_assets};
use crate::retarget::RetargetMap;
use crate::sculpt::MultiresHierarchy;
use crate::plugin::PluginRecord;
use crate::shapekey::MeshShapeKeys;
use crate::terrain::TerrainData;
use crate::transforms::{self, Delta, Precision, TransformRotation};
use crate::water_road::{RoadDoc, WaterBodyDoc};
use crate::world_partition::{StreamingState, WorldPartitionDoc};
use crate::{instances, references};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

pub type Result<T> = std::result::Result<T, SceneError>;
pub type Rotation = [f64; 4];
static NEXT_SAVE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneError(pub String);

impl fmt::Display for SceneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for SceneError {}

// Commands and queries have codes. Their old callers know only the message.
impl From<Error> for SceneError {
    fn from(error: Error) -> Self {
        Self(error.message)
    }
}

#[doc(hidden)]
pub fn fail<T>(message: impl Into<String>) -> Result<T> {
    Err(SceneError(message.into()))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Transform {
    pub translation: [f64; 3],
    /// Coordinates use metres and a right-handed Z-up space.
    pub rotation: TransformRotation,
    pub scale: [f64; 3],
    #[serde(default, skip_serializing_if = "Precision::is_default")]
    pub precision: Precision,
    #[serde(default, skip_serializing_if = "Delta::is_identity")]
    pub delta: Delta,
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            translation: [0.0; 3],
            rotation: TransformRotation::default(),
            scale: [1.0; 3],
            precision: Precision::default(),
            delta: Delta::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Geometry {
    Cube { size: [f64; 3] },
    Plane { size: [f64; 2] },
    Asset { id: String },
}

impl Geometry {
    /// The corners of a cube or plane: bit 0 of the index selects +X, bit 1 +Y and bit 2 +Z.
    /// A mesh asset has its vertices in the mesh, so it gives none here.
    pub fn corners(&self) -> Vec<[f64; 3]> {
        let (count, size) = match self {
            Self::Asset { .. } => (0, [0.0; 3]),
            Self::Cube { size } => (8, *size),
            Self::Plane { size: [x, y] } => (4, [*x, *y, 0.0]),
        };
        let corner = |i: usize| {
            std::array::from_fn(|axis| size[axis] * if (i >> axis) & 1 == 0 { -0.5 } else { 0.5 })
        };
        (0..count).map(corner).collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EntityKind {
    Empty,
    Mesh {
        geometry: Geometry,
        material: Option<String>,
    },
    Camera {
        vertical_fov_degrees: f64,
        near: f64,
        far: f64,
    },
    Light {
        color: [f64; 3],
        intensity: f64,
    },
    /// A copy of each member of a collection, placed by this entity.
    // The old `scene apply` does not offer it, so its schema stays as it is.
    #[schemars(skip)]
    Instance {
        collection: String,
    },
}

/// A set of entities. An instance shows a copy of each one.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Collection {
    #[serde(deserialize_with = "unique_set")]
    pub entities: BTreeSet<String>,
    /// False hides the entities. Their copies in instances are shown.
    pub visible: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Entity {
    pub name: String,
    pub parent: Option<String>,
    pub transform: Transform,
    pub content: EntityKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Material {
    pub base_color: [f64; 4],
    pub roughness: f64,
    pub metallic: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Door {
    pub entity: String,
    pub closed_rotation: Rotation,
    pub open_rotation: Rotation,
    pub duration_seconds: f64,
    pub progress: f64,
    pub target_open: bool,
    #[serde(default)]
    pub trigger_revision: u64,
}

impl Door {
    /// Rotation at the current progress. The door definition must already be valid.
    pub fn rotation(&self) -> Rotation {
        interpolate_rotation(self.closed_rotation, self.open_rotation, self.progress)
    }

    /// Whether the entity of the door has the rotation that the progress gives.
    pub(crate) fn agrees_with(&self, transform: &Transform) -> bool {
        let alignment = self
            .rotation()
            .iter()
            .zip(transform.rotation.quaternion().to_array())
            .map(|(a, b)| a * b)
            .sum::<f64>()
            .abs();
        (alignment - 1.0).abs() <= 1e-6
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Annotation {
    pub entity: Option<String>,
    pub position: [f64; 3],
    pub text: String,
}

/// Element domain supported by conditional selection and named selections.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SelectionDomain {
    Vertex,
    Edge,
    Face,
}

impl SelectionDomain {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Vertex => "vertex",
            Self::Edge => "edge",
            Self::Face => "face",
        }
    }

    pub const fn to_topology_domain(self) -> crate::mesh::topology::Domain {
        use crate::mesh::topology::Domain;
        match self {
            Self::Vertex => Domain::Vertex,
            Self::Edge => Domain::Edge,
            Self::Face => Domain::Face,
        }
    }

    pub const fn from_topology_domain(domain: crate::mesh::topology::Domain) -> Option<Self> {
        use crate::mesh::topology::Domain;
        match domain {
            Domain::Vertex => Some(Self::Vertex),
            Domain::Edge => Some(Self::Edge),
            Domain::Face => Some(Self::Face),
            Domain::Corner => None,
        }
    }
}

/// A saved selection stored per mesh asset in the scene document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NamedSelection {
    pub domain: SelectionDomain,
    pub ids: Vec<String>,
}

/// Binds a baked linear HDR OpenEXR lightmap texture asset to a static entity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LightmapBinding {
    /// Texture asset ID in `scene.textures`.
    pub texture: String,
    /// Corner `Vec2` UV layer name used for lightmap sampling.
    pub uv_layer: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    pub schema_version: u32,
    pub revision: u64,
    pub time_seconds: f64,
    #[serde(deserialize_with = "unique_map")]
    pub entities: BTreeMap<String, Entity>,
    #[serde(deserialize_with = "unique_map")]
    pub materials: BTreeMap<String, Material>,
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub mesh_assets: BTreeMap<String, MeshHandle>,
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub mesh_selections: BTreeMap<String, BTreeMap<String, NamedSelection>>,
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub collections: BTreeMap<String, Collection>,
    #[serde(deserialize_with = "unique_map")]
    pub doors: BTreeMap<String, Door>,
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub physics_bodies: BTreeMap<String, PhysicsBody>,
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub physics_colliders: BTreeMap<String, PhysicsCollider>,
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub physics_joints: BTreeMap<String, PhysicsJoint>,
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub physics_fields: BTreeMap<String, PhysicsField>,
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub sim_caches: BTreeMap<String, crate::sim_cache::SimCacheManifest>,
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub particle_systems: BTreeMap<String, crate::particles::ParticleSystem>,
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub fractures: BTreeMap<String, crate::fracture::FractureSet>,
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub gas_domains: BTreeMap<String, crate::gas::GasDomain>,
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub liquid_domains: BTreeMap<String, crate::liquid::LiquidDomain>,
    #[serde(default, skip_serializing_if = "GameData::is_empty")]
    pub game: GameData,
    #[serde(default, skip_serializing_if = "AudioData::is_empty")]
    pub audio: AudioData,
    pub active_camera: Option<String>,
    pub annotations: Vec<Annotation>,
    /// Editor state of the source program. Formora keeps it and does not use it.
    #[serde(
        default,
        deserialize_with = "crate::json::optional_unique_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub authoring_context: Option<Value>,
    /// Object state of the source program. Formora keeps it. Only the value
    /// `states.<entity>.parent_inverse` has an effect: it is part of the placement.
    #[serde(
        default,
        deserialize_with = "crate::json::optional_unique_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub object_context: Option<Value>,
    /// Real-time render settings stored by `render.settings`. Omitted when unset so older
    /// project documents remain byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_settings: Option<RenderSettings>,
    /// Animation actions keyed by action ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub actions: BTreeMap<String, Action>,
    /// Expression-based property drivers keyed by canonical target JSON Pointer. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub drivers: BTreeMap<String, Driver>,
    /// Relative shape keys keyed by mesh asset ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub shape_keys: BTreeMap<String, MeshShapeKeys>,
    /// Content-addressed 8-bit sRGB RGBA PNG image assets keyed by image ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub images: BTreeMap<String, ImageAsset>,
    /// Content-addressed texture assets (PNG/JPEG/HDR/EXR, UDIM, procedural) keyed by texture ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub textures: BTreeMap<String, crate::texture::TextureAsset>,
    /// Optional previous sample time (seconds) for motion-vector evaluation. Omitted when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_time_seconds: Option<f64>,
    /// Authored skeletal rigs and current FK poses keyed by rig ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub rigs: BTreeMap<String, RigData>,
    /// Skin bindings keyed by mesh asset ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub skin_bindings: BTreeMap<String, SkinBinding>,
    /// Kinematic capsule character controllers keyed by entity ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub characters: BTreeMap<String, CharacterConfig>,
    /// Cloth simulation components keyed by entity ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub cloth: BTreeMap<String, crate::cloth::ClothConfig>,
    /// Soft-body simulation components keyed by entity ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub softbodies: BTreeMap<String, crate::softbody::SoftBodyConfig>,
    /// Articulated capsule ragdoll definitions keyed by ragdoll ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub ragdolls: BTreeMap<String, RagdollData>,
    /// Bone and entity constraints keyed by constraint ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub constraints: BTreeMap<String, Constraint>,
    /// Poly and Bezier curves keyed by curve ID. Omitted when empty.
    /// NLA tracks keyed by rig ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub curves: BTreeMap<String, Curve>,
    /// Non-destructive modifier stacks keyed by entity ID. Omitted when empty.
    pub nla_tracks: BTreeMap<String, Vec<NlaTrack>>,
    /// Animation graphs (state machines and blend spaces) keyed by graph ID. Omitted when empty.
    /// Installed sandboxed WASM plugins keyed by plugin ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub modifiers: BTreeMap<String, Vec<Modifier>>,
    /// Multiresolution subdivision hierarchies keyed by mesh asset ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub multires: BTreeMap<String, MultiresHierarchy>,
    /// Procedural JSON node graphs keyed by graph ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub procedural_graphs: BTreeMap<String, ProceduralGraph>,
    /// Entity-to-procedural-graph bindings keyed by entity ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub procedural_bindings: BTreeMap<String, ProceduralBinding>,
    /// Authored material node graphs and parameter instances keyed by material ID. Omitted when empty.
    /// Tiled heightfield terrains keyed by terrain ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub material_graphs: BTreeMap<String, MaterialDef>,
    /// Registered external asset library project folders keyed by library name. Omitted when empty.
    /// Physical light definitions keyed by light ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub asset_libraries: BTreeMap<String, crate::asset_lib::AssetLibrary>,
    /// Read-only links to assets in external libraries keyed by local ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub asset_links: BTreeMap<String, crate::asset_lib::AssetLink>,
    /// Tags assigned to assets keyed by `"<kind>/<id>"`. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub asset_tags: BTreeMap<String, BTreeSet<String>>,
    /// Unresolved merge conflicts keyed by canonical JSON Pointer path. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub conflicts: BTreeMap<String, crate::merge::MergeConflict>,
    /// Named performance and resource budgets keyed by budget name. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub budgets: BTreeMap<String, crate::budget::BudgetSpec>,
    /// Tiled heightfield terrains keyed by terrain ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub terrains: BTreeMap<String, TerrainData>,
    /// Named 2D exclusion shapes shared by PCG scattering and road corridors. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub exclusion_shapes: BTreeMap<String, ExclusionShapeDoc>,
    /// Procedural content generation (PCG) graphs keyed by graph ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub pcg_graphs: BTreeMap<String, PcgGraphDoc>,
    /// World partition index and HLOD summary generated by `world.partition`. Omitted when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world_partition: Option<WorldPartitionDoc>,
    /// Transient runtime streaming residency state for `Stage::Streaming` evaluation.
    /// Never serialized into `project.json`.
    #[serde(skip)]
    pub streaming_state: Option<StreamingState>,
    /// Physical light definitions keyed by light ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub lights: BTreeMap<String, crate::lighting::LightDef>,
    /// Optional HDRI or solid-color environment lighting settings. Omitted when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<crate::lighting::EnvironmentDef>,
    /// Baked static lightmap bindings keyed by entity ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub lightmaps: BTreeMap<String, LightmapBinding>,
    /// Optional color management view transform settings. Omitted when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_view: Option<crate::color_mgmt::ColorViewSettings>,
    /// Physical camera lens and shutter parameters keyed by camera entity ID. Omitted when empty.
    /// Optional physical sky, atmosphere, cloud, fog, time, and weather settings. Omitted when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sky: Option<crate::sky::SkyData>,
    /// Water bodies (ocean, lake, river) keyed by water ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub camera_lens: BTreeMap<String, crate::postfx::CameraLens>,
    /// Content-addressed cluster LOD DAG entries keyed by mesh asset ID. Omitted when empty.
    pub waters: BTreeMap<String, WaterBodyDoc>,
    /// Spline roads keyed by road ID. Omitted when empty.
    /// Timeline sequences keyed by sequence ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub sequences: BTreeMap<String, crate::sequence::SequenceDoc>,
    /// Optional color management view transform settings. Omitted when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_view: Option<crate::color_mgmt::ColorViewSettings>,
    /// Compositor node graphs keyed by graph ID. Omitted when empty.
    /// Imported video/frame-sequence media clips keyed by media ID. Omitted when empty.
    /// 2D layered vector stroke drawings keyed by drawing ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub lod_assets: BTreeMap<String, LodEntry>,
    pub anim_graphs: BTreeMap<String, AnimGraph>,
    /// Skeletal retarget maps keyed by map ID. Omitted when empty.
    pub composite_graphs: BTreeMap<String, crate::composite::CompositeGraphDoc>,
    /// Camera tracking clips keyed by clip ID. Omitted when empty.
    /// Imported video/frame-sequence media clips keyed by media ID. Omitted when empty.
    /// Per-entity animated geometry caches keyed by entity ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub media_clips: BTreeMap<String, crate::edit_timeline::MediaAssetDoc>,
    /// Video/audio edit timelines keyed by edit ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub retarget_maps: BTreeMap<String, RetargetMap>,
    pub roads: BTreeMap<String, RoadDoc>,
    /// Camera tracking clips keyed by clip ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub tracking_clips: BTreeMap<String, crate::tracking_mask::TrackingClipDoc>,
    /// Keyframable closed cubic Bezier spline masks keyed by mask ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub masks: BTreeMap<String, crate::tracking_mask::SplineMaskDoc>,
    /// Video/audio edit timelines keyed by edit ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub edits: BTreeMap<String, crate::edit_timeline::EditTimelineDoc>,
    /// 2D layered vector stroke drawings keyed by drawing ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub drawings: BTreeMap<String, crate::drawing::DrawingDoc>,
    /// Per-entity animated geometry caches keyed by entity ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub geometry_caches: BTreeMap<String, GeometryCacheDoc>,
    /// Installed sandboxed WASM plugins keyed by plugin ID. Omitted when empty.
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub plugins: BTreeMap<String, PluginRecord>,
}

/// Quality preset for the unified real-time renderer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RenderQuality {
    Low,
    #[default]
    Medium,
    High,
    Ultra,
}

fn default_true() -> bool {
    true
}

/// Real-time renderer settings stored on a scene. Later 0.3 issues extend this struct.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RenderSettings {
    #[serde(default)]
    pub quality: RenderQuality,
    /// Exposure offset in EV stops (`-20.0..=20.0`).
    #[serde(default)]
    pub exposure: f64,
    #[serde(default = "default_true")]
    pub ssao: bool,
    #[serde(default = "default_true")]
    pub shadows: bool,
    /// Real-time irradiance probe grid global illumination settings (omitted when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gi: Option<crate::gi_settings::GiSettings>,
    /// Real-time screen-space reflection settings (omitted when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reflections: Option<crate::gi_settings::ReflectionSettings>,
    /// Real-time exponential height and froxel volumetric fog settings (omitted when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fog: Option<crate::gi_settings::FogSettings>,
    /// Temporal Anti-Aliasing settings. Omitted when unset (defaults to disabled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taa: Option<crate::postfx::TaaSettings>,
    /// Bright-pass bloom settings. Omitted when unset (defaults to disabled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bloom: Option<crate::postfx::BloomSettings>,
    /// Thin-lens depth-of-field settings. Omitted when unset (defaults to disabled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dof: Option<crate::postfx::DofSettings>,
    /// Motion blur settings. Omitted when unset (defaults to disabled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub motion_blur: Option<crate::postfx::MotionBlurSettings>,
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self {
            quality: RenderQuality::Medium,
            exposure: 0.0,
            ssao: true,
            shadows: true,
            gi: None,
            reflections: None,
            fog: None,
            taa: None,
            bloom: None,
            dof: None,
            motion_blur: None,
        }
    }
}

impl RenderSettings {
    /// Validate exposure bounds (`-20.0..=20.0`, finite), GI/SSR/fog, and post-processing settings.
    pub fn validate(&self) -> Result<()> {
        if !self.exposure.is_finite() || !(-20.0..=20.0).contains(&self.exposure) {
            return fail("render_settings.exposure must be finite and between -20 and 20");
        }
        if let Some(gi) = &self.gi {
            gi.validate()?;
        }
        if let Some(reflections) = &self.reflections {
            reflections.validate()?;
        }
        if let Some(fog) = &self.fog {
            fog.validate()?;
        }
        if let Some(taa) = &self.taa {
            taa.validate().map_err(|e| SceneError(e.message))?;
        }
        if let Some(bloom) = &self.bloom {
            bloom.validate().map_err(|e| SceneError(e.message))?;
        }
        Ok(())
    }
}

impl Default for Scene {
    fn default() -> Self {
        Self {
            schema_version: 1,
            revision: 0,
            time_seconds: 0.0,
            entities: BTreeMap::new(),
            materials: BTreeMap::new(),
            mesh_assets: BTreeMap::new(),
            mesh_selections: BTreeMap::new(),
            collections: BTreeMap::new(),
            doors: BTreeMap::new(),
            physics_bodies: BTreeMap::new(),
            physics_colliders: BTreeMap::new(),
            physics_joints: BTreeMap::new(),
            physics_fields: BTreeMap::new(),
            sim_caches: BTreeMap::new(),
            particle_systems: BTreeMap::new(),
            fractures: BTreeMap::new(),
            gas_domains: BTreeMap::new(),
            liquid_domains: BTreeMap::new(),
            game: GameData::default(),
            audio: AudioData::default(),
            active_camera: None,
            annotations: Vec::new(),
            authoring_context: None,
            object_context: None,
            render_settings: None,
            actions: BTreeMap::new(),
            drivers: BTreeMap::new(),
            shape_keys: BTreeMap::new(),
            images: BTreeMap::new(),
            previous_time_seconds: None,
            rigs: BTreeMap::new(),
            skin_bindings: BTreeMap::new(),
            characters: BTreeMap::new(),
            cloth: BTreeMap::new(),
            softbodies: BTreeMap::new(),
            ragdolls: BTreeMap::new(),
            constraints: BTreeMap::new(),
            curves: BTreeMap::new(),
            modifiers: BTreeMap::new(),
            multires: BTreeMap::new(),
            procedural_graphs: BTreeMap::new(),
            procedural_bindings: BTreeMap::new(),
            material_graphs: BTreeMap::new(),
            lights: BTreeMap::new(),
            environment: None,
            textures: BTreeMap::new(),
            asset_libraries: BTreeMap::new(),
            asset_links: BTreeMap::new(),
            asset_tags: BTreeMap::new(),
            conflicts: BTreeMap::new(),
            budgets: BTreeMap::new(),
            terrains: BTreeMap::new(),
            exclusion_shapes: BTreeMap::new(),
            pcg_graphs: BTreeMap::new(),
            world_partition: None,
            streaming_state: None,
            lightmaps: BTreeMap::new(),
            color_view: None,
            camera_lens: BTreeMap::new(),
            lod_assets: BTreeMap::new(),
            nla_tracks: BTreeMap::new(),
            anim_graphs: BTreeMap::new(),
            retarget_maps: BTreeMap::new(),
            sky: None,
            waters: BTreeMap::new(),
            roads: BTreeMap::new(),
            sequences: BTreeMap::new(),
            composite_graphs: BTreeMap::new(),
            tracking_clips: BTreeMap::new(),
            masks: BTreeMap::new(),
            color_view: None,
            media_clips: BTreeMap::new(),
            edits: BTreeMap::new(),
            drawings: BTreeMap::new(),
            geometry_caches: BTreeMap::new(),
            plugins: BTreeMap::new(),
        }
    }
}

pub(crate) fn unique_map<'de, D, T>(
    deserializer: D,
) -> std::result::Result<BTreeMap<String, T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Visitor<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Visitor<T> {
        type Value = BTreeMap<String, T>;
        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("a map with unique IDs")
        }
        fn visit_map<A: de::MapAccess<'de>>(
            self,
            mut access: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut values = BTreeMap::new();
            while let Some((key, value)) = access.next_entry::<String, T>()? {
                if values.insert(key.clone(), value).is_some() {
                    return Err(de::Error::custom(format!("duplicate ID: {key}")));
                }
            }
            Ok(values)
        }
    }
    deserializer.deserialize_map(Visitor(std::marker::PhantomData))
}

pub(crate) fn unique_set<'de, D, T>(deserializer: D) -> std::result::Result<BTreeSet<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Ord,
{
    let values = Vec::<T>::deserialize(deserializer)?;
    let count = values.len();
    let set: BTreeSet<T> = values.into_iter().collect();
    if set.len() != count {
        return Err(de::Error::custom("repeated item in a set"));
    }
    Ok(set)
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// Accepts canonical vertex group / bone names: 1..=128 ASCII bytes of `A-Z a-z 0-9 _ - .`
/// (excluding `.` and `..`), allowing side suffixes like `foot.L` and `thigh.R`.
pub fn valid_vertex_group_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_' || c == b'.')
}

/// Validates a vertex group or bone name, returning `input.invalid` on mismatch.
pub fn check_vertex_group_id(path: &str, id: &str) -> operation::Result<()> {
    if valid_vertex_group_id(id) {
        return Ok(());
    }
    let message = format!("{} is not a valid vertex group or bone name", quoted(id));
    Err(Error::new(Code::InputInvalid, path, message).hint("use 1 to 128 of A-Z a-z 0-9 _ - ."))
}

/// Accepts the ID of something new. `path` is the field of the input that has it.
pub fn check_new_id(path: &str, id: &str) -> operation::Result<()> {
    if valid_id(id) {
        return Ok(());
    }
    let message = format!("{} is not an ID", quoted(id));
    Err(Error::new(Code::InputInvalid, path, message).hint("use 1 to 128 of A-Z a-z 0-9 _ -"))
}

fn finite(values: &[f64]) -> bool {
    values.iter().all(|n| n.is_finite())
}
pub(crate) fn unit_rotation(q: &Rotation) -> bool {
    finite(q) && (q.iter().map(|n| n * n).sum::<f64>() - 1.0).abs() <= 1e-6
}
fn interpolate_rotation(a: Rotation, b: Rotation, progress: f64) -> Rotation {
    let sign = if a.iter().zip(b).map(|(a, b)| a * b).sum::<f64>() < 0.0 {
        -1.0
    } else {
        1.0
    };
    let mut q = [0.0; 4];
    for i in 0..4 {
        q[i] = a[i] * (1.0 - progress) + b[i] * sign * progress;
    }
    let length = q.iter().map(|n| n * n).sum::<f64>().sqrt();
    for n in &mut q {
        *n /= length;
    }
    q
}

impl Scene {
    /// Derive execution state without changing the authored revision or undo history.
    pub fn simulated(&self, commands: &[Command]) -> Result<Self> {
        self.validate()?;
        let mut result = self.clone();
        for command in commands {
            command.apply(&mut result)?;
            result.validate()?;
        }
        Ok(result)
    }

    /// The mesh asset `id`. Its file is read now if nobody did that before.
    pub fn mesh(&self, id: &str) -> operation::Result<&MeshAsset> {
        let handle = self
            .mesh_assets
            .get(id)
            .ok_or_else(|| unknown_mesh("", id))?;
        let mesh = handle.get()?;
        // The rules of the scene passed over it as long as it was not read.
        self.check_mesh(id, handle)
            .map_err(operation::scene_invalid)?;
        Ok(mesh)
    }

    /// Reads the files of all mesh assets, so that [`Scene::validate`] checks each of them.
    pub fn read_meshes(&self) -> operation::Result<()> {
        self.mesh_assets
            .values()
            .try_for_each(|mesh| mesh.get().map(drop))
    }

    /// The mesh assets in memory. In a scene that does not come from a project folder these
    /// are all of them.
    pub fn loaded_meshes(&self) -> impl Iterator<Item = (&String, &MeshAsset)> {
        let meshes = self.mesh_assets.iter();
        meshes.filter_map(|(id, mesh)| Some((id, mesh.loaded()?)))
    }

    /// Accepts a mesh that nobody has read. [`Scene::mesh`] checks it then.
    fn check_mesh(&self, id: &str, handle: &MeshHandle) -> Result<()> {
        self.check_mesh_pub(id, handle)
    }

    pub(crate) fn check_mesh_pub(&self, id: &str, handle: &MeshHandle) -> Result<()> {
        let Some(mesh) = handle.loaded() else {
            return Ok(());
        };
        handle
            .validate()
            .map_err(|e| SceneError(format!("mesh asset {id}: {e}")))?;
        for (slot, material) in mesh.material_slots.iter().enumerate() {
            if let Some(material) = material {
                if !self.materials.contains_key(material) {
                    return fail(format!(
                        "mesh asset {id}: missing material {material} in slot {slot}"
                    ));
                }
            }
        }
        Ok(())
    }

    /// Removes IDs from saved selections on `mesh_id` that no longer exist in `mesh`.
    pub fn prune_mesh_selections(&mut self, mesh_id: &str, mesh: &crate::mesh::topology::Mesh) {
        if let Some(selections) = self.mesh_selections.get_mut(mesh_id) {
            for selection in selections.values_mut() {
                selection.ids.retain(|id| match selection.domain {
                    SelectionDomain::Vertex => mesh.vertex(id).is_ok(),
                    SelectionDomain::Edge => mesh.edge(id).is_ok(),
                    SelectionDomain::Face => mesh.face(id).is_ok(),
                });
            }
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema_version != 1 {
            return fail("unsupported scene schema version");
        }
        if !self.time_seconds.is_finite() || self.time_seconds < 0.0 {
            return fail("scene time must be finite and nonnegative");
        }
        if let Some(prev) = self.previous_time_seconds {
            if !prev.is_finite() || prev < 0.0 {
                return fail("previous_time_seconds must be finite and nonnegative");
            }
        }
        if let Some(settings) = &self.render_settings {
            settings.validate()?;
        }
        if let Some(cv) = &self.color_view {
            crate::color_mgmt::validate_color_view(cv).map_err(|e| SceneError(e.message))?;
        }
        for (cam_id, lens) in &self.camera_lens {
            if !valid_id(cam_id) {
                return fail(format!("invalid camera_lens entity ID: {cam_id}"));
            }
            match self.entities.get(cam_id).map(|e| &e.content) {
                Some(EntityKind::Camera { .. }) => {}
                _ => {
                    return fail(format!(
                        "camera_lens refers to missing or non-camera entity: {cam_id}"
                    ));
                }
            }
            lens.validate().map_err(|e| SceneError(e.message))?;
        }
        for (id, asset) in &self.mesh_assets {
            if !valid_id(id) {
                return fail(format!("invalid mesh asset ID: {id}"));
            }
            self.check_mesh(id, asset)?;
        }
        for (mesh_id, selections) in &self.mesh_selections {
            if !self.mesh_assets.contains_key(mesh_id) {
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
        transforms::validate(self)?;
        for (id, entity) in &self.entities {
            if !valid_id(id) {
                return fail(format!("invalid entity ID: {id}"));
            }
            match &entity.content {
                // The collection is checked with the other references.
                EntityKind::Empty | EntityKind::Instance { .. } => {}
                EntityKind::Mesh { geometry, material } => {
                    let sizes: &[f64] = match geometry {
                        Geometry::Cube { size } => size,
                        Geometry::Plane { size } => size,
                        Geometry::Asset { id } => {
                            if !self.mesh_assets.contains_key(id) {
                                return fail(format!("missing mesh asset: {id}"));
                            }
                            &[]
                        }
                    };
                    if !finite(sizes) || sizes.iter().any(|n| *n <= 0.0) {
                        return fail(format!("invalid geometry size: {id}"));
                    }
                    if material
                        .as_ref()
                        .is_some_and(|m| !self.materials.contains_key(m))
                    {
                        return fail(format!("missing material: {id}"));
                    }
                }
                EntityKind::Camera {
                    vertical_fov_degrees,
                    near,
                    far,
                } => {
                    if !finite(&[*vertical_fov_degrees, *near, *far])
                        || *vertical_fov_degrees <= 0.0
                        || *vertical_fov_degrees >= 180.0
                        || *near <= 0.0
                        || *far <= *near
                    {
                        return fail(format!("invalid camera: {id}"));
                    }
                }
                EntityKind::Light { color, intensity } => {
                    if !finite(color)
                        || color.iter().any(|n| *n < 0.0)
                        || !intensity.is_finite()
                        || *intensity < 0.0
                    {
                        return fail(format!("invalid light: {id}"));
                    }
                }
            }
        }
        for (id, material) in &self.materials {
            if !valid_id(id)
                || !finite(&material.base_color)
                || material.base_color.iter().any(|v| !(0.0..=1.0).contains(v))
                || ![material.roughness, material.metallic]
                    .iter()
                    .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
            {
                return fail(format!("invalid material: {id}"));
            }
        }
        if let Some(id) = self.collections.keys().find(|id| !valid_id(id)) {
            return fail(format!("invalid collection ID: {id}"));
        }
        // A missing parent has its own message above.
        references::check(self)?;
        for (entity_id, binding) in &self.lightmaps {
            if !self.entities.contains_key(entity_id) {
                return fail(format!(
                    "lightmap binding references missing entity: {entity_id}"
                ));
            }
            if !self.textures.contains_key(&binding.texture) {
                return fail(format!(
                    "lightmap binding for {entity_id} references missing texture: {}",
                    binding.texture
                ));
            }
            if binding.uv_layer.is_empty() {
                return fail(format!(
                    "lightmap binding for {entity_id} has an empty uv_layer"
                ));
            }
        }
        crate::particles::validate_scene(self)?;
        crate::fracture::validate_scene(self)?;
        if let Some(id) = &self.active_camera {
            if !matches!(
                self.entities.get(id).map(|e| &e.content),
                Some(EntityKind::Camera { .. })
            ) {
                return fail("active camera must refer to a camera entity");
            }
        }
        let mut controlled = BTreeSet::new();
        for (id, door) in &self.doors {
            if !valid_id(id)
                || !controlled.insert(&door.entity)
                || !unit_rotation(&door.closed_rotation)
                || !unit_rotation(&door.open_rotation)
                || !door.duration_seconds.is_finite()
                || door.duration_seconds <= 0.0
                || !door.progress.is_finite()
                || !(0.0..=1.0).contains(&door.progress)
            {
                return fail(format!("invalid door: {id}"));
            }
            if !door.agrees_with(&self.entities[&door.entity].transform) {
                return fail(format!("door rotation disagrees with progress: {id}"));
            }
        }
        for note in &self.annotations {
            if note.text.trim().is_empty() || !finite(&note.position) {
                return fail("invalid annotation");
            }
        }
        crate::physics::validate(self)?;
        crate::cloth::validate(self)?;
        crate::softbody::validate(self)?;
        crate::gas::validate(self)?;
        crate::liquid::validate(self)?;
        crate::game::validate(self)?;
        crate::audio::validate(self)?;
        instances::check(self)?;
        crate::shapekey::validate(self)?;
        crate::sculpt::validate(self)?;
        crate::lod::validate(self)?;
        crate::image::validate(self)?;
        crate::motion::validate(self)?;
        crate::constraints::validate(self)?;
        crate::curve::validate(self)?;
        crate::modifier::validate(self)?;
        crate::procedural::validate(self)?;
        crate::material_graph::validate_scene(self)?;
        crate::asset_lib::validate(self)?;
        crate::budget::validate(self)?;
        crate::terrain::validate(self)?;
        crate::pcg::validate(self)?;
        crate::world_partition::validate(self)?;
        crate::lighting::validate_scene(self).map_err(|e| SceneError(e.message))?;
        crate::anim_graph::validate(self)?;
        crate::retarget::validate(self)?;
        crate::sky::validate(self)?;
        crate::water_road::validate(self)?;
        crate::sequence::validate(self)?;
        crate::composite::validate(self)?;
        crate::tracking_mask::validate_clips(self)?;
        crate::tracking_mask::validate_masks(self)?;
        crate::edit_timeline::validate(self)?;
        crate::drawing::validate(self)?;
        crate::geom_cache::validate(self)?;
        crate::plugin::validate(self)?;
        crate::anim::validate(self)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read(path).map_err(|e| SceneError(e.to_string()))?;
        let scene: Self = serde_json::from_slice(&raw).map_err(|e| SceneError(e.to_string()))?;
        scene.validate()?;
        Ok(scene)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let name = path
            .file_name()
            .ok_or_else(|| SceneError("scene path needs a filename".into()))?
            .to_string_lossy();
        let temporary = parent.join(format!(
            ".{name}.formora-{}-{}.tmp",
            std::process::id(),
            NEXT_SAVE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut bytes = serde_json::to_vec_pretty(self).map_err(|e| SceneError(e.to_string()))?;
        bytes.push(b'\n');
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|e| SceneError(e.to_string()))?;
        let saved = (|| {
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, path)
        })()
        .map_err(|e: std::io::Error| SceneError(e.to_string()));
        if saved.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        saved
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    SetMeshAsset {
        id: String,
        asset: MeshAsset,
    },
    SetMeshVertices {
        id: String,
        #[serde(deserialize_with = "unique_map")]
        positions: BTreeMap<String, [f64; 3]>,
    },
    DeleteMeshAsset {
        id: String,
    },
    CreateEntity {
        id: String,
        entity: Entity,
    },
    SetTransform {
        id: String,
        transform: Transform,
    },
    DeleteEntity {
        id: String,
    },
    SetMaterial {
        id: String,
        material: Material,
    },
    SetActiveCamera {
        id: Option<String>,
    },
    CreateDoor {
        id: String,
        entity: String,
        closed_rotation: Rotation,
        open_rotation: Rotation,
        duration_seconds: f64,
    },
    SetDoorDuration {
        id: String,
        duration_seconds: f64,
    },
    TriggerDoor {
        id: String,
        open: bool,
    },
    Advance {
        seconds: f64,
    },
    Annotate {
        annotation: Annotation,
    },
}

impl Command {
    /// An error has the path of the command field, for example `/id`. The scene can be half
    /// changed after an error, so apply it to a copy.
    pub fn apply(&self, scene: &mut Scene) -> operation::Result<()> {
        self.apply_inner(scene, None)
    }

    /// Applies the command while recording pre-mutation values into `undo`.
    pub(crate) fn apply_tracked(
        &self,
        scene: &mut Scene,
        undo: &mut crate::delta::SceneUndo,
    ) -> operation::Result<()> {
        self.apply_inner(scene, Some(undo))
    }

    fn apply_inner(
        &self,
        scene: &mut Scene,
        mut undo: Option<&mut crate::delta::SceneUndo>,
    ) -> operation::Result<()> {
        match self {
            Self::SetMeshAsset { id, asset } => {
                if let Some(u) = undo.as_deref_mut() {
                    u.record_mesh_asset(scene, id);
                }
                let handle: MeshHandle = asset.clone().into();
                if self_has_selections(scene, id) {
                    if let Ok((mesh, _)) = handle.topology() {
                        if let Some(u) = undo.as_deref_mut() {
                            u.record_mesh_selection(scene, id);
                        }
                        scene.prune_mesh_selections(id, mesh);
                    }
                }
                scene.mesh_assets.insert(id.clone(), handle);
                if scene.multires.contains_key(id) {
                    if let Some(u) = undo.as_deref_mut() {
                        u.record_multires(scene, id);
                    }
                    scene.multires.remove(id);
                }
            }
            Self::SetMeshVertices { id, positions } => {
                if positions.is_empty() {
                    let message = "mesh vertex edit must not be empty";
                    return Err(Error::new(Code::InputInvalid, "/positions", message));
                }
                if !scene.mesh_assets.contains_key(id) {
                    return Err(unknown_mesh("/id", id));
                }
                if let Some(u) = undo.as_deref_mut() {
                    u.record_mesh_asset(scene, id);
                }
                let asset = scene
                    .mesh_assets
                    .get_mut(id)
                    .ok_or_else(|| unknown_mesh("/id", id))?
                    .make_mut()?;
                for (vertex, position) in positions {
                    *asset.vertices.get_mut(vertex).ok_or_else(|| {
                        let message = format!("unknown mesh vertex: {}", shortened(vertex));
                        Error::new(Code::InputInvalid, pointer("/positions", vertex), message)
                    })? = *position;
                }
                if let Some(recipe) = &mut asset.recipe {
                    recipe.edited = true;
                }
            }
            Self::DeleteMeshAsset { id } => {
                if !scene.mesh_assets.contains_key(id) {
                    return Err(unknown_mesh("/id", id));
                }
                let mut anim_users = BTreeSet::new();
                references::each(scene, |from, named, name| {
                    if named == references::Named::Mesh
                        && name == id.as_str()
                        && matches!(
                            from,
                            references::Referrer::Action(_) | references::Referrer::Driver(_)
                        )
                    {
                        anim_users.insert(from.to_string());
                    }
                });
                if !anim_users.is_empty() {
                    return Err(crate::operations::structure::in_use("mesh", id, anim_users));
                }
                if let Some(u) = undo.as_deref_mut() {
                    u.record_mesh_asset_removed(scene, id);
                    if scene.mesh_selections.contains_key(id) {
                        u.record_mesh_selection(scene, id);
                    }
                    if scene.shape_keys.contains_key(id) {
                        u.record_shape_keys(scene, id);
                    }
                    if scene.skin_bindings.contains_key(id) {
                        u.record_skin_binding(scene, id);
                    }
                    if scene.multires.contains_key(id) {
                        u.record_multires(scene, id);
                    if scene.lod_assets.contains_key(id) {
                        u.record_lod_asset(scene, id);
                    for (eid, cache) in &scene.geometry_caches {
                        if cache.mesh == *id {
                            u.record_geometry_cache(scene, eid);
                        }
                    }
                }
                scene.mesh_assets.remove(id);
                scene.mesh_selections.remove(id);
                scene.shape_keys.remove(id);
                scene.skin_bindings.remove(id);
                scene.multires.remove(id);
                scene.lod_assets.remove(id);
                scene.geometry_caches.retain(|_, c| c.mesh != *id);
            }
            Self::CreateEntity { id, entity } => {
                if scene.entities.contains_key(id) {
                    let message = format!("entity exists: {id}");
                    return Err(Error::new(Code::EntityExists, "/id", message));
                }
                if let Some(u) = undo.as_deref_mut() {
                    u.record_entity(scene, id, entity.parent.is_some());
                }
                scene.entities.insert(id.clone(), entity.clone());
            }
            Self::SetTransform { id, transform } => {
                if !scene.entities.contains_key(id) {
                    return Err(unknown_entity(scene, "/id", id));
                }
                if let Some(u) = undo.as_deref_mut() {
                    u.record_entity(scene, id, false);
                }
                scene.entities.get_mut(id).expect("checked").transform = transform.clone();
            }
            Self::DeleteEntity { id } => {
                if !scene.entities.contains_key(id) {
                    return Err(unknown_entity(scene, "/id", id));
                }
                if let Some(u) = undo.as_deref_mut() {
                    u.record_entity_removed(scene, id);
                    for (cid, col) in &scene.collections {
                        if col.entities.contains(id) {
                            u.record_collection(scene, cid);
                        }
                    }
                    if scene.physics_bodies.contains_key(id) {
                        u.record_physics_body(scene, id);
                    }
                    if scene.physics_colliders.contains_key(id) {
                        u.record_physics_collider(scene, id);
                    }
                    if scene.characters.contains_key(id) {
                        u.record_character(scene, id);
                    }
                    if scene.modifiers.contains_key(id) {
                        u.record_modifiers(scene, id);
                    if scene.lightmaps.contains_key(id) {
                        u.record_lightmap(scene, id);
                    }
                    if scene.camera_lens.contains_key(id) {
                        u.record_camera_lens(scene, id);
                    if scene.cloth.contains_key(id) {
                        u.record_cloth(scene, id);
                    }
                    if scene.softbodies.contains_key(id) {
                        u.record_softbody(scene, id);
                    if scene.geometry_caches.contains_key(id) {
                        u.record_geometry_cache(scene, id);
                    }
                    if scene.game.components.contains_key(id) {
                        u.record_game(scene);
                    }
                    if scene
                        .object_context
                        .as_ref()
                        .and_then(|c| c.get("states")?.get(id))
                        .is_some()
                    {
                        u.record_object_context(scene);
                    }
                }
                remove_entity(scene, id);
            }
            Self::SetMaterial { id, material } => {
                if let Some(u) = undo.as_deref_mut() {
                    u.record_material(scene, id);
                    if scene.material_graphs.contains_key(id) {
                        u.record_material_graph(scene, id);
                    }
                }
                scene.materials.insert(id.clone(), material.clone());
                scene.material_graphs.remove(id);
            }
            Self::SetActiveCamera { id } => {
                if let Some(u) = undo.as_deref_mut() {
                    u.record_active_camera(scene);
                }
                scene.active_camera = id.clone();
            }
            Self::CreateDoor {
                id,
                entity,
                closed_rotation,
                open_rotation,
                duration_seconds,
            } => {
                if scene.doors.contains_key(id) {
                    let message = format!("door exists: {id}");
                    return Err(Error::new(Code::DoorExists, "/id", message));
                }
                if !scene.entities.contains_key(entity) {
                    return Err(unknown_entity(scene, "/entity", entity));
                }
                if let Some(u) = undo.as_deref_mut() {
                    u.record_entity(scene, entity, false);
                    u.record_door(scene, id);
                }
                scene
                    .entities
                    .get_mut(entity)
                    .expect("checked")
                    .transform
                    .rotation = (*closed_rotation).into();
                scene.doors.insert(
                    id.clone(),
                    Door {
                        entity: entity.clone(),
                        closed_rotation: *closed_rotation,
                        open_rotation: *open_rotation,
                        duration_seconds: *duration_seconds,
                        progress: 0.0,
                        target_open: false,
                        trigger_revision: 0,
                    },
                );
            }
            Self::SetDoorDuration {
                id,
                duration_seconds,
            } => {
                if !scene.doors.contains_key(id) {
                    return Err(unknown_door(id));
                }
                if let Some(u) = undo.as_deref_mut() {
                    u.record_door(scene, id);
                }
                scene.doors.get_mut(id).expect("checked").duration_seconds = *duration_seconds;
            }
            Self::TriggerDoor { id, open } => {
                let next_rev = scene
                    .doors
                    .get(id)
                    .ok_or_else(|| unknown_door(id))?
                    .trigger_revision
                    .checked_add(1)
                    .ok_or_else(|| invalid("door trigger revision exhausted"))?;
                if let Some(u) = undo.as_deref_mut() {
                    u.record_door(scene, id);
                }
                let door = scene.doors.get_mut(id).expect("checked");
                door.trigger_revision = next_rev;
                door.target_open = *open;
            }
            Self::Advance { seconds } => {
                if !seconds.is_finite() || *seconds < 0.0 {
                    let message = "time step must be finite and nonnegative";
                    return Err(Error::new(Code::InputInvalid, "/seconds", message));
                }
                if let Some(u) = undo.as_deref_mut() {
                    u.record_time_seconds(scene);
                }
                scene.time_seconds += seconds;
                let door_ids: Vec<String> = if undo.is_some() {
                    scene.doors.keys().cloned().collect()
                } else {
                    Vec::new()
                };
                if let Some(u) = undo.as_deref_mut() {
                    for did in &door_ids {
                        let entity_id = scene.doors[did].entity.clone();
                        u.record_door(scene, did);
                        if scene.entities.contains_key(&entity_id) {
                            u.record_entity(scene, &entity_id, false);
                        }
                    }
                }
                for door in scene.doors.values_mut() {
                    let delta = seconds / door.duration_seconds;
                    door.progress = if door.target_open {
                        (door.progress + delta).min(1.0)
                    } else {
                        (door.progress - delta).max(0.0)
                    };
                    scene
                        .entities
                        .get_mut(&door.entity)
                        .ok_or_else(|| invalid("missing door entity"))?
                        .transform
                        .rotation = interpolate_rotation(
                        door.closed_rotation,
                        door.open_rotation,
                        door.progress,
                    )
                    .into();
                }
            }
            Self::Annotate { annotation } => {
                if let Some(u) = undo {
                    u.record_annotation_push(scene);
                }
                scene.annotations.push(annotation.clone());
            }
        }
        Ok(())
    }
}

fn self_has_selections(scene: &Scene, id: &str) -> bool {
    scene.mesh_selections.contains_key(id)
}

fn invalid(message: &str) -> Error {
    Error::new(Code::SceneInvalid, "", message)
}

/// `entity.not_found`, with the closest IDs of the scene in its hint.
pub fn unknown_entity(scene: &Scene, path: &str, id: &str) -> Error {
    let message = format!("unknown entity: {}", shortened(id));
    let hint = did_you_mean(id, scene.entities.keys().map(String::as_str));
    Error::new(Code::EntityNotFound, path, message).hint(hint)
}

pub fn unknown_mesh(path: &str, id: &str) -> Error {
    let message = format!("unknown mesh asset: {}", shortened(id));
    Error::new(Code::MeshNotFound, path, message)
}

fn unknown_door(id: &str) -> Error {
    let message = format!("unknown door: {}", shortened(id));
    Error::new(Code::DoorNotFound, "/id", message)
}

/// The object state of each entity, by its ID, if the scene has any.
pub(crate) fn object_states(context: &mut Option<Value>) -> Option<&mut Map<String, Value>> {
    context.as_mut()?.get_mut("states")?.as_object_mut()
}

/// Removes the saved placement of a deleted entity. Otherwise a new entity with the
/// same ID would take it over.
pub(crate) fn forget_placement(context: &mut Option<Value>, id: &str) {
    if let Some(states) = object_states(context) {
        states.remove(id);
    }
}

/// Removes an entity, its collection memberships and its saved placement. False if there
/// is no such entity. Other references stay, and validation refuses them.
pub(crate) fn remove_entity(scene: &mut Scene, id: &str) -> bool {
    if scene.entities.remove(id).is_none() {
        return false;
    }
    for collection in scene.collections.values_mut() {
        collection.entities.remove(id);
    }
    scene.physics_bodies.remove(id);
    scene.physics_colliders.remove(id);
    scene.characters.remove(id);
    scene.modifiers.remove(id);
    scene.lightmaps.remove(id);
    scene.camera_lens.remove(id);
    scene.cloth.remove(id);
    scene.softbodies.remove(id);
    scene.geometry_caches.remove(id);
    scene.game.components.remove(id);
    forget_placement(&mut scene.object_context, id);
    true
}

#[derive(Debug, Clone)]
pub struct Editor {
    scene: Scene,
    undo: Vec<Scene>,
}

impl Editor {
    pub fn new(scene: Scene) -> Result<Self> {
        scene.validate()?;
        Ok(Self {
            scene,
            undo: Vec::new(),
        })
    }
    pub fn scene(&self) -> &Scene {
        &self.scene
    }
    fn next_revision(&self, expected: Option<u64>) -> Result<u64> {
        if expected.is_some_and(|r| r != self.scene.revision) {
            return fail("stale scene revision");
        }
        self.scene
            .revision
            .checked_add(1)
            .ok_or_else(|| SceneError("scene revision exhausted".into()))
    }
    /// A batch commits once. Any invalid command leaves both scene and undo history unchanged.
    pub fn apply(&mut self, commands: &[Command], expected_revision: Option<u64>) -> Result<u64> {
        if commands.is_empty() {
            return fail("empty command batch");
        }
        let revision = self.next_revision(expected_revision)?;
        let mut candidate = self.scene.clone();
        for command in commands {
            command.apply(&mut candidate)?;
            candidate.validate()?;
        }
        candidate.revision = revision;
        self.undo
            .push(std::mem::replace(&mut self.scene, candidate));
        Ok(revision)
    }
    pub fn undo(&mut self, expected_revision: Option<u64>) -> Result<u64> {
        let revision = self.next_revision(expected_revision)?;
        let mut restored = self
            .undo
            .pop()
            .ok_or_else(|| SceneError("nothing to undo".into()))?;
        restored.revision = revision;
        self.scene = restored;
        Ok(revision)
    }
}

/// A small room with a hinged door. Rendering and input consume this same scene.
pub fn room_demo() -> Result<Scene> {
    let mut commands = Vec::new();
    for (id, color) in [
        ("floor_material", [0.35, 0.38, 0.42, 1.0]),
        ("wall_material", [0.75, 0.75, 0.7, 1.0]),
        ("door_material", [0.8, 0.35, 0.12, 1.0]),
    ] {
        commands.push(Command::SetMaterial {
            id: id.into(),
            material: Material {
                base_color: color,
                roughness: 0.7,
                metallic: 0.0,
            },
        });
    }
    let parts = [
        ("floor", [0.0, 0.0, -0.1], [8.0, 6.0, 0.2], "floor_material"),
        (
            "north_wall",
            [0.0, 3.0, 1.5],
            [8.0, 0.2, 3.0],
            "wall_material",
        ),
        (
            "west_wall",
            [-4.0, 0.0, 1.5],
            [0.2, 6.0, 3.0],
            "wall_material",
        ),
        (
            "east_wall",
            [4.0, 0.0, 1.5],
            [0.2, 6.0, 3.0],
            "wall_material",
        ),
        (
            "south_left",
            [-2.3, -3.0, 1.5],
            [3.4, 0.2, 3.0],
            "wall_material",
        ),
        (
            "south_right",
            [2.3, -3.0, 1.5],
            [3.4, 0.2, 3.0],
            "wall_material",
        ),
        (
            "door_header",
            [0.0, -3.0, 2.7],
            [1.2, 0.2, 0.6],
            "wall_material",
        ),
    ];
    for (id, translation, size, material) in parts {
        commands.push(Command::CreateEntity {
            id: id.into(),
            entity: Entity {
                name: id.into(),
                parent: None,
                transform: Transform {
                    translation,
                    ..Transform::default()
                },
                content: EntityKind::Mesh {
                    geometry: Geometry::Cube { size },
                    material: Some(material.into()),
                },
            },
        });
    }
    commands.push(Command::CreateEntity {
        id: "door_hinge".into(),
        entity: Entity {
            name: "Door hinge".into(),
            parent: None,
            transform: Transform {
                translation: [-0.6, -3.0, 0.0],
                ..Transform::default()
            },
            content: EntityKind::Empty,
        },
    });
    commands.push(Command::CreateEntity {
        id: "door_panel".into(),
        entity: Entity {
            name: "Door".into(),
            parent: Some("door_hinge".into()),
            transform: Transform {
                translation: [0.6, 0.0, 1.2],
                ..Transform::default()
            },
            content: EntityKind::Mesh {
                geometry: Geometry::Cube {
                    size: [1.2, 0.12, 2.4],
                },
                material: Some("door_material".into()),
            },
        },
    });
    let (sin, cos) = (std::f64::consts::FRAC_PI_4).sin_cos();
    commands.push(Command::CreateDoor {
        id: "front_door".into(),
        entity: "door_hinge".into(),
        closed_rotation: [0.0, 0.0, 0.0, 1.0],
        open_rotation: [0.0, 0.0, sin, cos],
        duration_seconds: 1.0,
    });
    let (sin, cos) = (8.0_f64.atan2(2.5) / 2.0).sin_cos();
    commands.push(Command::CreateEntity {
        id: "camera".into(),
        entity: Entity {
            name: "Preview camera".into(),
            parent: None,
            transform: Transform {
                translation: [0.0, -8.0, 4.0],
                rotation: [sin, 0.0, 0.0, cos].into(),
                ..Transform::default()
            },
            content: EntityKind::Camera {
                vertical_fov_degrees: 60.0,
                near: 0.1,
                far: 1000.0,
            },
        },
    });
    commands.push(Command::SetActiveCamera {
        id: Some("camera".into()),
    });
    commands.push(Command::CreateEntity {
        id: "light".into(),
        entity: Entity {
            name: "Room light".into(),
            parent: None,
            transform: Transform {
                translation: [0.0, 0.0, 5.0],
                ..Transform::default()
            },
            content: EntityKind::Light {
                color: [1.0, 0.95, 0.85],
                intensity: 100.0,
            },
        },
    });
    let mut editor = Editor::new(Scene::default())?;
    editor.apply(&commands, Some(0))?;
    Ok(editor.scene)
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use crate::mesh::topology::Mesh;

    #[test]
    fn mesh_selections_validate_and_prune_all_domains() {
        let mut scene = Scene::default();
        let mesh = Mesh::from_faces(
            &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            &[[0, 1, 2]],
        )
        .unwrap();
        scene.mesh_selections.insert(
            "missing_mesh".into(),
            BTreeMap::from([(
                "s".into(),
                NamedSelection {
                    domain: SelectionDomain::Vertex,
                    ids: vec!["v0".into()],
                },
            )]),
        );
        assert!(scene.validate().is_err());

        scene.mesh_selections.clear();
        scene
            .mesh_assets
            .insert("tri".into(), MeshHandle::from_topology(mesh.clone(), None));
        scene.mesh_selections.insert(
            "tri".into(),
            BTreeMap::from([(
                "bad name".into(),
                NamedSelection {
                    domain: SelectionDomain::Face,
                    ids: vec!["f0".into()],
                },
            )]),
        );
        assert!(scene.validate().is_err());

        scene.mesh_selections.insert(
            "tri".into(),
            BTreeMap::from([
                (
                    "vs".into(),
                    NamedSelection {
                        domain: SelectionDomain::Vertex,
                        ids: vec!["v0".into(), "v9".into()],
                    },
                ),
                (
                    "es".into(),
                    NamedSelection {
                        domain: SelectionDomain::Edge,
                        ids: vec!["e0".into(), "e9".into()],
                    },
                ),
                (
                    "fs".into(),
                    NamedSelection {
                        domain: SelectionDomain::Face,
                        ids: vec!["f0".into(), "f9".into()],
                    },
                ),
            ]),
        );
        assert!(scene.validate().is_ok());
        scene.prune_mesh_selections("tri", &mesh);
        assert_eq!(scene.mesh_selections["tri"]["vs"].ids, vec!["v0"]);
        assert_eq!(scene.mesh_selections["tri"]["es"].ids, vec!["e0"]);
        assert_eq!(scene.mesh_selections["tri"]["fs"].ids, vec!["f0"]);
        assert_eq!(SelectionDomain::Vertex.as_str(), "vertex");
        assert_eq!(SelectionDomain::Edge.as_str(), "edge");
        assert_eq!(SelectionDomain::Face.as_str(), "face");
        assert_eq!(
            SelectionDomain::from_topology_domain(crate::mesh::topology::Domain::Corner),
            None
        );
        assert_eq!(
            SelectionDomain::from_topology_domain(SelectionDomain::Vertex.to_topology_domain()),
            Some(SelectionDomain::Vertex)
        );
        assert_eq!(
            SelectionDomain::from_topology_domain(SelectionDomain::Edge.to_topology_domain()),
            Some(SelectionDomain::Edge)
        );
        assert_eq!(
            SelectionDomain::from_topology_domain(SelectionDomain::Face.to_topology_domain()),
            Some(SelectionDomain::Face)
        );
    }

    #[test]
    fn command_apply_tracked_covers_mesh_door_and_advance_paths() {
        use crate::delta::SceneUndo;
        let mesh: MeshAsset = serde_json::from_value(serde_json::json!({
            "vertices": {"a": [0.0, 0.0, 0.0], "b": [1.0, 0.0, 0.0], "c": [0.0, 1.0, 0.0]},
            "triangles": {"t": {
                "vertices": ["a", "b", "c"], "uv_layers": {}, "corner_normals": null, "material_slot": null
            }},
            "material_slots": []
        }))
        .unwrap();
        let mut scene = Scene::default();
        let mut undo = SceneUndo::default();
        Command::SetMeshAsset {
            id: "m".into(),
            asset: mesh,
        }
        .apply_tracked(&mut scene, &mut undo)
        .unwrap();
        scene.mesh_selections.insert(
            "m".into(),
            BTreeMap::from([(
                "sel".into(),
                NamedSelection {
                    domain: SelectionDomain::Vertex,
                    ids: vec!["a".into()],
                },
            )]),
        );
        // Replacing a mesh asset that already has selections prunes stale IDs.
        let smaller_mesh: MeshAsset = serde_json::from_value(serde_json::json!({
            "vertices": {"x": [0.0, 0.0, 0.0], "y": [1.0, 0.0, 0.0], "z": [0.0, 1.0, 0.0]},
            "triangles": {"t": {
                "vertices": ["x", "y", "z"], "uv_layers": {}, "corner_normals": null, "material_slot": null
            }},
            "material_slots": []
        }))
        .unwrap();
        Command::SetMeshAsset {
            id: "m".into(),
            asset: smaller_mesh,
        }
        .apply_tracked(&mut scene, &mut undo)
        .unwrap();
        assert!(scene.mesh_selections["m"]["sel"].ids.is_empty());
        Command::SetMeshVertices {
            id: "m".into(),
            positions: BTreeMap::from([("x".into(), [0.5, 0.0, 0.0])]),
        }
        .apply_tracked(&mut scene, &mut undo)
        .unwrap();
        assert!(
            Command::SetMeshVertices {
                id: "m".into(),
                positions: BTreeMap::from([("nope".into(), [0.0, 0.0, 0.0])]),
            }
            .apply_tracked(&mut scene, &mut undo)
            .is_err()
        );
        assert!(
            Command::SetMeshVertices {
                id: "missing".into(),
                positions: BTreeMap::from([("a".into(), [0.0, 0.0, 0.0])]),
            }
            .apply_tracked(&mut scene, &mut undo)
            .is_err()
        );
        assert!(
            Command::SetMeshVertices {
                id: "m".into(),
                positions: BTreeMap::new(),
            }
            .apply_tracked(&mut scene, &mut undo)
            .is_err()
        );
        Command::DeleteMeshAsset { id: "m".into() }
            .apply_tracked(&mut scene, &mut undo)
            .unwrap();
        assert!(scene.mesh_assets.is_empty());
        assert!(scene.mesh_selections.is_empty());
        assert!(
            Command::DeleteMeshAsset { id: "m".into() }
                .apply_tracked(&mut scene, &mut undo)
                .is_err()
        );
        Command::CreateEntity {
            id: "e".into(),
            entity: Entity {
                name: "e".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Empty,
            },
        }
        .apply_tracked(&mut scene, &mut undo)
        .unwrap();
        Command::CreateDoor {
            id: "d".into(),
            entity: "e".into(),
            closed_rotation: [0.0, 0.0, 0.0, 1.0],
            open_rotation: [
                0.0,
                0.0,
                std::f64::consts::FRAC_1_SQRT_2,
                std::f64::consts::FRAC_1_SQRT_2,
            ],
            duration_seconds: 1.0,
        }
        .apply_tracked(&mut scene, &mut undo)
        .unwrap();
        Command::SetDoorDuration {
            id: "d".into(),
            duration_seconds: 2.0,
        }
        .apply_tracked(&mut scene, &mut undo)
        .unwrap();
        Command::TriggerDoor {
            id: "d".into(),
            open: true,
        }
        .apply_tracked(&mut scene, &mut undo)
        .unwrap();
        Command::Advance { seconds: 0.5 }
            .apply_tracked(&mut scene, &mut undo)
            .unwrap();
        // Cover error paths on tracked CreateDoor / SetDoorDuration / TriggerDoor / Advance.
        assert!(
            Command::CreateDoor {
                id: "d".into(),
                entity: "e".into(),
                closed_rotation: [0.0, 0.0, 0.0, 1.0],
                open_rotation: [
                    0.0,
                    0.0,
                    std::f64::consts::FRAC_1_SQRT_2,
                    std::f64::consts::FRAC_1_SQRT_2,
                ],
                duration_seconds: 1.0,
            }
            .apply_tracked(&mut scene, &mut undo)
            .is_err()
        );
        assert!(
            Command::CreateDoor {
                id: "d2".into(),
                entity: "missing".into(),
                closed_rotation: [0.0, 0.0, 0.0, 1.0],
                open_rotation: [
                    0.0,
                    0.0,
                    std::f64::consts::FRAC_1_SQRT_2,
                    std::f64::consts::FRAC_1_SQRT_2,
                ],
                duration_seconds: 1.0,
            }
            .apply_tracked(&mut scene, &mut undo)
            .is_err()
        );
        assert!(
            Command::SetDoorDuration {
                id: "missing".into(),
                duration_seconds: 1.0,
            }
            .apply_tracked(&mut scene, &mut undo)
            .is_err()
        );
        assert!(
            Command::TriggerDoor {
                id: "missing".into(),
                open: true,
            }
            .apply_tracked(&mut scene, &mut undo)
            .is_err()
        );
        assert!(
            Command::Advance { seconds: -1.0 }
                .apply_tracked(&mut scene, &mut undo)
                .is_err()
        );
        assert!(
            Command::DeleteEntity {
                id: "missing".into(),
            }
            .apply_tracked(&mut scene, &mut undo)
            .is_err()
        );
        assert!(
            Command::SetTransform {
                id: "missing".into(),
                transform: Transform::default(),
            }
            .apply_tracked(&mut scene, &mut undo)
            .is_err()
        );
    }
}
