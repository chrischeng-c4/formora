//! The operations that need only the scene, and `ops.*`. See `docs/operations.md`.
mod collections;
mod feedback;
mod query;
mod rename;
pub(crate) mod structure;

use crate::error::{Code, Error, quoted};
use crate::evaluated::MAX_INSTANCE_DEPTH;
use crate::instances;
use crate::operation::{
    EditContext, Effect, Example, Operation, ProjectUse, QueryContext, RegistrationError, Registry,
    Result,
};
use crate::scene::{
    Annotation, Command, Entity, EntityKind, Geometry, Material, Rotation, Scene, Transform,
    check_new_id, unit_rotation, unknown_entity, unknown_mesh,
};
use crate::transforms::{
    Delta, EulerOrder, NamedSpace, TransformSpace, custom_basis_mat3, decompose, from_euler,
    invert_affine, local_matrix, orthonormal_basis_from_mat4, world_matrix,
};
use glam::{DMat3, DMat4, DQuat, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Calls [`Registry::add`] for each operation of this crate.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cube = || ("scene.create", json!({"id": "box", "kind": "cube"}));
    let door = || {
        let input = json!({
            "id": "hatch", "entity": "box", "closed_rotation": [0, 0, 0, 1],
            "open_rotation": [0, 0, 1, 0], "duration_seconds": 2
        });
        ("door.create", input)
    };
    // Each appears once its target is registered.
    for (alias, target) in [
        ("batch", "batch.run"),
        ("query", "scene.query"),
        ("redo", "history.redo"),
        ("serve", "serve.run"),
        ("undo", "history.undo"),
        ("validate", "validate.run"),
    ] {
        registry.alias(alias, target)?;
    }
    for operation in [
        crate::batch::operation(),
        crate::serve::operation(),
        Operation::query("ops.list", "List or search the operations", list)
            .without_project()
            .example(json!({"domain": "scene", "search": "parent"})),
        Operation::query(
            "ops.describe",
            "Show the schemas, units, defaults and examples of one operation",
            describe,
        )
        .without_project()
        .example(json!({"name": "scene.create"})),
        Operation::edit(
            "scene.create",
            "Create an entity: empty, cube, plane, mesh, camera, light or collection instance",
            create,
        )
        .example(json!({
            "id": "floor", "kind": "cube", "size": [4, 3, 0.1], "translation": [0, 0, -0.05]
        }))
        .example(json!({
            "id": "eye", "kind": "camera", "translation": [0, -8, 1.6],
            "rotation_euler_degrees": [90, 0, 0], "vertical_fov_degrees": 40
        })),
        Operation::edit(
            "scene.set_transform",
            "Move, turn or scale an entity",
            set_transform,
        )
        .example_after(
            [cube()],
            json!({"id": "box", "translation": [0, 0, 1.5], "rotation_euler_degrees": [0, 0, 90]}),
        ),
        Operation::edit(
            "scene.rename",
            "Give an entity, mesh, material or collection a new ID or name; every reference follows",
            rename::rename,
        )
        .example_after(
            [cube()],
            json!({"id": "box", "new_id": "crate", "name": "Crate"}),
        ),
        Operation::edit(
            "scene.rename_many",
            "Batch-rename names or IDs of entities, meshes, materials or collections matching a filter",
            rename::rename_many,
        )
        .example_after(
            [cube()],
            json!({"of": "entities", "where": {"name": "box"}, "field": "name", "find": "box", "replace": "crate"}),
        ),
        Operation::edit(
            "scene.reparent",
            "Move an entity below another parent, or make it a root",
            structure::reparent,
        )
        .example_after(
            [
                cube(),
                ("scene.create", json!({"id": "group", "kind": "empty"})),
            ],
            json!({"id": "box", "parent": "group"}),
        ),
        Operation::edit(
            "scene.duplicate",
            "Copy an entity and its descendants",
            structure::duplicate,
        )
        .example_after(
            [cube()],
            json!({"id": "box", "new_id": "box2", "linked": true, "offset": [2, 0, 0]}),
        ),
        Operation::edit(
            "scene.delete",
            "Delete an entity, with recursive also its descendants",
            structure::delete,
        )
        .example_after([cube()], json!({"id": "box"})),
        Operation::query(
            "scene.query",
            "Find entities, meshes, materials or collections with filters and get chosen fields, in pages",
            query::query,
        )
        .example_after(
            [cube()],
            json!({"where": {"kind": "mesh"}, "fields": ["id", "world_bounds"], "limit": 50}),
        ),
        Operation::edit(
            "collection.create",
            "Make an empty collection",
            collections::create,
        )
        .example(json!({"id": "chairs"})),
        Operation::edit(
            "collection.link",
            "Add entities to a collection or take them out",
            collections::link,
        )
        .example_after(
            [cube(), ("collection.create", json!({"id": "boxes"}))],
            json!({"id": "boxes", "add": ["box"]}),
        ),
        Operation::edit(
            "collection.set_visible",
            "Show or hide the entities of a collection",
            collections::set_visible,
        )
        .example_after(
            [("collection.create", json!({"id": "boxes"}))],
            json!({"id": "boxes", "visible": false}),
        ),
        Operation::edit(
            "collection.delete",
            "Delete a collection; its entities stay",
            collections::delete,
        )
        .example_after(
            [("collection.create", json!({"id": "boxes"}))],
            json!({"id": "boxes"}),
        ),
        Operation::edit(
            "scene.set_active_camera",
            "Choose the camera that images use",
            set_active_camera,
        )
        .example_after(
            [("scene.create", json!({"id": "eye", "kind": "camera"}))],
            json!({"id": "eye"}),
        ),
        Operation::edit(
            "scene.advance",
            "Advance the scene time and move the doors",
            advance,
        )
        .example(json!({"seconds": 0.5})),
        Operation::edit(
            "material.set",
            "Create or replace a material with a color, roughness and metalness",
            set_material,
        )
        .example(json!({
            "id": "brick", "base_color": [0.5, 0.15, 0.1, 1], "roughness": 0.9, "metallic": 0
        })),
        Operation::edit(
            "door.create",
            "Make an entity a door that turns between two rotations",
            create_door,
        )
        .example_after([cube()], door().1),
        Operation::edit(
            "door.set_duration",
            "Change how long a door takes to open or close",
            set_door_duration,
        )
        .example_after(
            [cube(), door()],
            json!({"id": "hatch", "duration_seconds": 4}),
        ),
        Operation::edit(
            "door.trigger",
            "Start to open or close a door; scene.advance moves it",
            trigger_door,
        )
        .example_after([cube(), door()], json!({"id": "hatch", "open": true})),
        Operation::edit(
            "annotation.add",
            "Leave a note at a point of the scene for a person or an agent",
            annotate,
        )
        .example(json!({"text": "The window goes here", "position": [1, 0, 1.2]})),
        Operation::query(
            "annotation.list",
            "List scene annotations in order, optionally filtered by entity ID",
            list_annotations,
        )
        .example_after(
            [(
                "annotation.add",
                json!({"text": "Check clearance", "position": [1, 0, 1]}),
            )],
            json!({}),
        ),
    ] {
        registry.add(operation)?;
    }
    for operation in crate::project::operations::operations() {
        registry.add(operation)?;
    }
    for operation in feedback::operations() {
        registry.add(operation)?;
    }
    for operation in crate::asset_lib::operations() {
        registry.add(operation)?;
    }
    for operation in crate::merge::operations() {
        registry.add(operation)?;
    }
    registry.add_evaluator(crate::geom_cache::evaluator())?;
    Ok(())
}

// ---- ops ----

/// The most results of a search that names no limit.
const DEFAULT_RESULTS: usize = 20;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct List {
    /// Only operations of this domain, for example mesh. The whole name has to match.
    domain: Option<String>,
    /// Words that must all occur in the name, the summary or an input field. Best match first.
    search: Option<String>,
    /// The most entries. The default is 20 with search, and otherwise all.
    #[schemars(range(min = 1, max = 1000))]
    limit: Option<usize>,
}

#[derive(Serialize, JsonSchema)]
struct Listed {
    /// The number of matches before the limit.
    total: usize,
    /// The name, summary and effect of each one.
    operations: Vec<Listing>,
}

#[derive(Serialize, JsonSchema)]
struct Listing {
    name: String,
    summary: String,
    effect: Effect,
}

fn list(cx: &mut QueryContext, input: List) -> Result<Listed> {
    let search = input.search.as_deref();
    let found = cx
        .registry()
        .search(input.domain.as_deref(), search.unwrap_or_default());
    let limit = input
        .limit
        .unwrap_or(search.map_or(usize::MAX, |_| DEFAULT_RESULTS));
    Ok(Listed {
        total: found.len(),
        operations: found
            .into_iter()
            .take(limit)
            .map(|operation| Listing {
                name: operation.name().into(),
                summary: operation.summary().into(),
                effect: operation.effect(),
            })
            .collect(),
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Describe {
    /// The operation, for example scene.create.
    name: String,
}

#[derive(Serialize, JsonSchema)]
struct Description {
    name: String,
    /// One line for search results.
    summary: String,
    /// What a call can change.
    effect: Effect,
    /// Whether a call needs a project.
    project: ProjectUse,
    /// The JSON Schema of the input.
    input: Value,
    /// The JSON Schema of the result.
    output: Value,
    /// Complete inputs, each with the edits that a new project needs before it.
    examples: Vec<Example>,
}

fn describe(cx: &mut QueryContext, input: Describe) -> Result<Description> {
    let operation = cx.registry().find(&input.name).map_err(|error| Error {
        path: "/name".into(),
        ..error
    })?;
    Ok(Description {
        name: operation.name().into(),
        summary: operation.summary().into(),
        effect: operation.effect(),
        project: operation.project(),
        input: operation.input_schema(),
        output: operation.output_schema(),
        examples: operation.examples().to_vec(),
    })
}

// ---- scene ----

/// What an edit made or changed.
#[derive(Serialize, JsonSchema)]
struct Target {
    /// The ID from the input.
    id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Kind {
    /// Only a placement, for example a group or a pivot
    Empty,
    /// A box around its origin
    Cube,
    /// A rectangle in its XY plane that faces +Z
    Plane,
    /// A mesh asset, named by the field mesh
    Mesh,
    /// Looks along its -Z axis, with +Y up
    Camera,
    /// Shines equally in all directions
    Light,
    /// A copy of each member of a collection, named by the field collection
    Instance,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Create {
    /// The new ID: 1 to 128 of A-Z a-z 0-9 _ -
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// What the entity is.
    kind: Kind,
    /// Text for people. The default is the ID.
    name: Option<String>,
    /// The entity that this one moves with. The placement is relative to it.
    parent: Option<String>,
    /// Side lengths in metres, above 0: x, y, z of a cube or x, y of a plane. The default is 1 each.
    #[schemars(length(min = 2, max = 3))]
    size: Option<Vec<f64>>,
    /// The mesh asset. Required for the kind mesh.
    mesh: Option<String>,
    /// The collection that an instance shows. Required for the kind instance.
    collection: Option<String>,
    /// The material of a cube, plane or mesh.
    material: Option<String>,
    /// Vertical angle of view of a camera in degrees, above 0 and below 180. The default is 60.
    #[schemars(extend("exclusiveMinimum" = 0, "exclusiveMaximum" = 180))]
    vertical_fov_degrees: Option<f64>,
    /// Closest distance that a camera sees, in metres, above 0. The default is 0.1.
    #[schemars(extend("exclusiveMinimum" = 0))]
    near: Option<f64>,
    /// Farthest distance that a camera sees, in metres, above near. The default is 1000.
    #[schemars(extend("exclusiveMinimum" = 0))]
    far: Option<f64>,
    /// Linear RGB of a light, each from 0. The default is 1, 1, 1.
    #[schemars(inner(range(min = 0)))]
    color: Option<[f64; 3]>,
    /// Strength of a light, from 0. The default is 100.
    #[schemars(range(min = 0))]
    intensity: Option<f64>,
    /// Position in metres. The default is 0, 0, 0.
    translation: Option<[f64; 3]>,
    /// Unit quaternion x, y, z, w. The default is 0, 0, 0, 1.
    rotation: Option<Rotation>,
    /// Degrees about the fixed X, then Y, then Z axis of the parent. Not together with rotation.
    rotation_euler_degrees: Option<[f64; 3]>,
    /// Factors along x, y, z. The default is 1, 1, 1.
    scale: Option<[f64; 3]>,
    /// The complete stored placement in metres and radians, in place of the other placement fields.
    transform: Option<Transform>,
}

fn invalid(path: &str, message: impl Into<String>) -> Error {
    Error::new(Code::InputInvalid, path, message)
}

/// The default of a field that is on unless the caller turns it off.
fn yes() -> bool {
    true
}

fn require_entity(scene: &Scene, path: &str, id: &str) -> Result<()> {
    if scene.entities.contains_key(id) {
        return Ok(());
    }
    Err(unknown_entity(scene, path, id))
}

fn require_collection(scene: &Scene, path: &str, id: &str) -> Result<()> {
    if scene.collections.contains_key(id) {
        return Ok(());
    }
    let message = format!("there is no collection {}", quoted(id));
    Err(Error::new(Code::CollectionNotFound, path, message).hint("make it with collection.create"))
}

fn require_material(scene: &Scene, path: &str, id: &str) -> Result<()> {
    if scene.materials.contains_key(id) {
        return Ok(());
    }
    let message = format!("there is no material {}", quoted(id));
    Err(Error::new(Code::MaterialNotFound, path, message).hint("make it with material.set"))
}

/// The scene format has the same rule, but its message cannot name the field.
fn check_rotation(path: &str, rotation: &Rotation) -> Result<()> {
    if unit_rotation(rotation) {
        return Ok(());
    }
    Err(invalid(path, "a quaternion x, y, z, w needs the length 1"))
}

/// The placement fields that `scene.create` and `scene.set_transform` have in common.
struct Placement {
    translation: Option<[f64; 3]>,
    rotation: Option<Rotation>,
    rotation_euler_degrees: Option<[f64; 3]>,
    scale: Option<[f64; 3]>,
    transform: Option<Transform>,
}

impl Placement {
    /// Fields that are left out keep the value of `transform`. A `relative` change adds the
    /// translation, turns after the present rotation and multiplies the scale.
    fn change(self, transform: &mut Transform, relative: bool) -> Result<()> {
        if let Some(whole) = self.transform {
            if relative {
                let message = "transform is the whole placement, so it cannot be relative";
                return Err(invalid("/transform", message));
            }
            if self.translation.is_some()
                || self.rotation.is_some()
                || self.rotation_euler_degrees.is_some()
                || self.scale.is_some()
            {
                let message = "transform is the whole placement and excludes the other fields";
                return Err(invalid("/transform", message));
            }
            *transform = whole;
            return Ok(());
        }
        if self.rotation.is_some() && self.rotation_euler_degrees.is_some() {
            let message = "give either rotation or rotation_euler_degrees";
            return Err(invalid("/rotation_euler_degrees", message));
        }
        if let Some(translation) = self.translation {
            transform.translation = if relative {
                std::array::from_fn(|axis| transform.translation[axis] + translation[axis])
            } else {
                translation
            };
        }
        let mut rotation = self.rotation;
        if let Some(rotation) = &rotation {
            check_rotation("/rotation", rotation)?;
        }
        if let Some(degrees) = self.rotation_euler_degrees {
            let radians = degrees.map(f64::to_radians);
            rotation = Some(from_euler(radians, EulerOrder::Xyz).to_array());
        }
        if let Some(rotation) = rotation {
            transform.rotation = if relative {
                // The present rotation takes in its delta, which would else turn last.
                let turned = DQuat::from_array(rotation).normalize() * transform.turn();
                let delta = Delta::default();
                transform.delta.euler = delta.euler;
                transform.delta.quaternion_wxyz = delta.quaternion_wxyz;
                turned.normalize().to_array().into()
            } else {
                rotation.into()
            };
        }
        if let Some(scale) = self.scale {
            transform.scale = if relative {
                std::array::from_fn(|axis| transform.scale[axis] * scale[axis])
            } else {
                scale
            };
        }
        Ok(())
    }
}

/// The sides of a cube or plane, each above 0.
fn sides<const N: usize>(size: Option<Vec<f64>>) -> Result<[f64; N]> {
    let Some(size) = size else {
        return Ok([1.0; N]);
    };
    if let Some(i) = size.iter().position(|side| *side <= 0.0) {
        return Err(invalid(&format!("/size/{i}"), "a side needs to be above 0"));
    }
    let count = size.len();
    size.try_into()
        .map_err(|_| invalid("/size", format!("this kind has {N} sides, not {count}")))
}

/// Refuses a field that the kind of the entity would silently ignore.
fn check_kind_fields(input: &Create) -> Result<()> {
    use Kind::{Camera, Cube, Instance, Light, Mesh, Plane};
    let kind = &input.kind;
    let solid = matches!(kind, Cube | Plane | Mesh);
    let camera = matches!(kind, Camera);
    let light = matches!(kind, Light);
    for (field, given, used, by) in [
        (
            "size",
            input.size.is_some(),
            matches!(kind, Cube | Plane),
            "cube and plane",
        ),
        ("mesh", input.mesh.is_some(), matches!(kind, Mesh), "mesh"),
        (
            "collection",
            input.collection.is_some(),
            matches!(kind, Instance),
            "instance",
        ),
        (
            "material",
            input.material.is_some(),
            solid,
            "cube, plane and mesh",
        ),
        (
            "vertical_fov_degrees",
            input.vertical_fov_degrees.is_some(),
            camera,
            "camera",
        ),
        ("near", input.near.is_some(), camera, "camera"),
        ("far", input.far.is_some(), camera, "camera"),
        ("color", input.color.is_some(), light, "light"),
        ("intensity", input.intensity.is_some(), light, "light"),
    ] {
        if given && !used {
            let message = format!("the field {field} is only for the kind {by}");
            return Err(invalid(&format!("/{field}"), message));
        }
    }
    Ok(())
}

fn create(cx: &mut EditContext, input: Create) -> Result<Target> {
    check_new_id("/id", &input.id)?;
    check_kind_fields(&input)?;
    let scene = cx.scene();
    if let Some(parent) = &input.parent {
        require_entity(scene, "/parent", parent)?;
    }
    if let Some(material) = &input.material {
        require_material(scene, "/material", material)?;
    }
    let solid = |geometry| EntityKind::Mesh {
        geometry,
        material: input.material,
    };
    let content = match input.kind {
        Kind::Empty => EntityKind::Empty,
        Kind::Cube => solid(Geometry::Cube {
            size: sides(input.size)?,
        }),
        Kind::Plane => solid(Geometry::Plane {
            size: sides(input.size)?,
        }),
        Kind::Mesh => {
            let Some(id) = input.mesh else {
                let message = "the kind mesh needs the ID of a mesh asset";
                return Err(invalid("/mesh", message));
            };
            if !scene.mesh_assets.contains_key(&id) {
                return Err(unknown_mesh("/mesh", &id));
            }
            solid(Geometry::Asset { id })
        }
        Kind::Camera => {
            let near = input.near.unwrap_or(0.1);
            let far = input.far.unwrap_or(1000.0);
            if far <= near {
                // Without far the caller can only have given near.
                let path = input.far.map_or("/near", |_| "/far");
                let message = format!("far ({far} m) needs to be above near ({near} m)");
                return Err(invalid(path, message));
            }
            EntityKind::Camera {
                vertical_fov_degrees: input.vertical_fov_degrees.unwrap_or(60.0),
                near,
                far,
            }
        }
        Kind::Light => EntityKind::Light {
            color: input.color.unwrap_or([1.0; 3]),
            intensity: input.intensity.unwrap_or(100.0),
        },
        Kind::Instance => instance(scene, input.collection)?,
    };
    let mut transform = Transform::default();
    Placement {
        translation: input.translation,
        rotation: input.rotation,
        rotation_euler_degrees: input.rotation_euler_degrees,
        scale: input.scale,
        transform: input.transform,
    }
    .change(&mut transform, false)?;
    let id = input.id;
    cx.apply_command(Command::CreateEntity {
        id: id.clone(),
        entity: Entity {
            name: input.name.unwrap_or_else(|| id.clone()),
            parent: input.parent,
            transform,
            content,
        },
    })?;
    Ok(Target { id })
}

/// An instance of `collection`. A new one is in no collection, so it can make no cycle.
fn instance(scene: &Scene, collection: Option<String>) -> Result<EntityKind> {
    let Some(collection) = collection else {
        let message = "the kind instance needs the ID of a collection";
        return Err(invalid("/collection", message));
    };
    require_collection(scene, "/collection", &collection)?;
    let deep = instances::unfold(scene)
        .is_ok_and(|unfolded| unfolded[collection.as_str()].depth >= MAX_INSTANCE_DEPTH);
    if deep {
        let message = format!(
            "an instance of {} would nest more than {MAX_INSTANCE_DEPTH} deep",
            quoted(&collection)
        );
        return Err(Error::new(Code::LimitExceeded, "/collection", message));
    }
    Ok(EntityKind::Instance { collection })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ObjectPivot {
    /// Entity origin (or world origin when transforming about world origin).
    Origin,
    /// Center of the entity's geometry world bounding box.
    BoundsCenter,
    /// Explicit world-space point given in `pivot_point`.
    Point,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetTransform {
    /// The entity to place. Fields that are left out keep their value.
    id: String,
    /// Position in metres, relative to the parent (or in `space` when set).
    translation: Option<[f64; 3]>,
    /// Unit quaternion x, y, z, w. It replaces every stored rotation channel.
    rotation: Option<Rotation>,
    /// Degrees about the fixed X, then Y, then Z axis. Not together with rotation.
    rotation_euler_degrees: Option<[f64; 3]>,
    /// Factors along x, y, z.
    scale: Option<[f64; 3]>,
    /// The complete stored placement in metres and radians, in place of the other placement fields.
    transform: Option<Transform>,
    /// Add the translation, turn about the axes of the parent after the present rotation, and
    /// multiply the scale, in place of setting them.
    #[serde(default)]
    relative: bool,
    /// Optional coordinate space: `world`, `local`, `parent`, or a custom orthonormal basis `{ x, y, z }`.
    space: Option<TransformSpace>,
    /// Optional pivot point for space-based rotation/scale: `origin`, `bounds_center`, or `point`.
    pivot: Option<ObjectPivot>,
    /// Explicit world-space pivot coordinates in metres when `pivot` is `point`.
    pivot_point: Option<[f64; 3]>,
}

fn entity_local_bounds_center(scene: &Scene, entity: &Entity) -> Option<DVec3> {
    let EntityKind::Mesh { geometry, .. } = &entity.content else {
        return None;
    };
    match geometry {
        Geometry::Cube { .. } | Geometry::Plane { .. } => Some(DVec3::ZERO),
        Geometry::Asset { id } => {
            let asset = scene.mesh(id).ok()?;
            let mut iter = asset.vertices.values().copied();
            let first = iter.next()?;
            let mut min = DVec3::from_array(first);
            let mut max = min;
            for p in iter {
                let v = DVec3::from_array(p);
                min = min.min(v);
                max = max.max(v);
            }
            Some((min + max) * 0.5)
        }
    }
}

fn set_transform_in_space(
    scene: &Scene,
    id: &str,
    entity: &Entity,
    input: SetTransform,
) -> Result<Transform> {
    if input.transform.is_some() {
        return Err(invalid(
            "/transform",
            "transform is the whole placement and cannot be combined with space or pivot",
        ));
    }
    if input.rotation.is_some() && input.rotation_euler_degrees.is_some() {
        return Err(invalid(
            "/rotation_euler_degrees",
            "give either rotation or rotation_euler_degrees",
        ));
    }
    let space = input
        .space
        .unwrap_or(TransformSpace::Named(NamedSpace::World));
    let pivot_mode = input.pivot.unwrap_or(ObjectPivot::Origin);
    if pivot_mode == ObjectPivot::Point && input.pivot_point.is_none() {
        return Err(invalid(
            "/pivot_point",
            "pivot_point is required when pivot is point",
        ));
    }
    if pivot_mode != ObjectPivot::Point && input.pivot_point.is_some() {
        return Err(invalid(
            "/pivot_point",
            "pivot_point is only used when pivot is point",
        ));
    }

    let current_local =
        local_matrix(&entity.transform).map_err(|e| Error::new(Code::SceneInvalid, "/id", e.0))?;
    let current_world =
        world_matrix(scene, id).map_err(|e| Error::new(Code::SceneInvalid, "/id", e.0))?;
    let parent_world = match &entity.parent {
        Some(parent_id) => world_matrix(scene, parent_id)
            .map_err(|e| Error::new(Code::SceneInvalid, "/id", e.0))?,
        None => DMat4::IDENTITY,
    };

    let basis = match space {
        TransformSpace::Named(NamedSpace::World) => DMat3::IDENTITY,
        TransformSpace::Named(NamedSpace::Local) => {
            if invert_affine(current_local).is_none() {
                return Err(Error::new(
                    Code::TransformSingular,
                    "/space",
                    format!(
                        "entity {} has a singular local transform (for example a scale component is 0)",
                        quoted(id)
                    ),
                )
                .hint("set non-zero scale values before querying or transforming in local space"));
            }
            orthonormal_basis_from_mat4(current_world).ok_or_else(|| {
                Error::new(
                    Code::TransformSingular,
                    "/space",
                    format!("entity {} has a singular world transform", quoted(id)),
                )
                .hint("ensure the entity and its parents have non-zero scale")
            })?
        }
        TransformSpace::Named(NamedSpace::Parent) => {
            if entity.parent.is_some() {
                orthonormal_basis_from_mat4(parent_world).ok_or_else(|| {
                    Error::new(
                        Code::TransformSingular,
                        "/space",
                        "parent entity has a singular world transform",
                    )
                    .hint("ensure parent entities have non-zero scale")
                })?
            } else {
                DMat3::IDENTITY
            }
        }
        TransformSpace::Named(NamedSpace::Normal) => {
            return Err(invalid(
                "/space",
                "normal space applies only to mesh element transforms, not scene.set_transform",
            ));
        }
        TransformSpace::Custom(custom) => {
            custom_basis_mat3(&custom).map_err(|msg| invalid("/space", msg))?
        }
    };

    let pivot_world = match pivot_mode {
        ObjectPivot::Origin => match space {
            TransformSpace::Named(NamedSpace::World) => DVec3::ZERO,
            _ => current_world.w_axis.truncate(),
        },
        ObjectPivot::BoundsCenter => {
            let local_center = entity_local_bounds_center(scene, entity).unwrap_or(DVec3::ZERO);
            current_world.transform_point3(local_center)
        }
        ObjectPivot::Point => {
            let pt = input.pivot_point.unwrap();
            if !pt.iter().all(|v| v.is_finite()) {
                return Err(invalid("/pivot_point", "pivot_point values must be finite"));
            }
            DVec3::from_array(pt)
        }
    };

    let t = input.translation.unwrap_or([0.0; 3]);
    if !t.iter().all(|v| v.is_finite()) {
        return Err(invalid("/translation", "translation values must be finite"));
    }
    let s = input.scale.unwrap_or([1.0; 3]);
    if !s.iter().all(|v| v.is_finite()) {
        return Err(invalid("/scale", "scale values must be finite"));
    }
    let rot_quat = if let Some(q) = input.rotation {
        check_rotation("/rotation", &q)?;
        DQuat::from_array(q).normalize()
    } else if let Some(deg) = input.rotation_euler_degrees {
        if !deg.iter().all(|v| v.is_finite()) {
            return Err(invalid(
                "/rotation_euler_degrees",
                "rotation_euler_degrees values must be finite",
            ));
        }
        from_euler(deg.map(f64::to_radians), EulerOrder::Xyz)
    } else {
        DQuat::IDENTITY
    };

    // Build delta matrix in space frame: scale -> rotate -> translate, around pivot_world.
    let basis4 = DMat4::from_mat3(basis);
    let basis4_t = DMat4::from_mat3(basis.transpose());
    let delta_space = DMat4::from_scale_rotation_translation(
        DVec3::from_array(s),
        rot_quat,
        DVec3::from_array(t),
    );
    let pivot_to_origin = DMat4::from_translation(-pivot_world);
    let origin_to_pivot = DMat4::from_translation(pivot_world);
    let delta_world = origin_to_pivot * basis4 * delta_space * basis4_t * pivot_to_origin;
    let new_world = delta_world * current_world;

    let new_local = if entity.parent.is_some() {
        let parent_inv = invert_affine(parent_world).ok_or_else(|| {
            Error::new(
                Code::TransformSingular,
                "/space",
                "parent entity has a singular world transform",
            )
            .hint("ensure parent entities have non-zero scale")
        })?;
        parent_inv * new_world
    } else {
        new_world
    };

    let (new_t, new_r, new_s) = decompose(new_local, DVec3::from_array(entity.transform.scale));
    let mut transform = entity.transform.clone();
    transform.translation = new_t.to_array();
    transform.rotation = new_r.to_array().into();
    transform.scale = new_s.to_array();
    transform.delta = Delta::default();
    Ok(transform)
}

fn set_transform(cx: &mut EditContext, input: SetTransform) -> Result<Target> {
    let id = input.id.clone();
    let Some(entity) = cx.scene().entities.get(&id).cloned() else {
        return Err(unknown_entity(cx.scene(), "/id", &id));
    };
    let transform = if input.space.is_some() || input.pivot.is_some() {
        set_transform_in_space(cx.scene(), &id, &entity, input)?
    } else if input.pivot_point.is_some() {
        return Err(invalid(
            "/pivot_point",
            "pivot_point is only used when pivot is point",
        ));
    } else {
        let mut transform = entity.transform;
        Placement {
            translation: input.translation,
            rotation: input.rotation,
            rotation_euler_degrees: input.rotation_euler_degrees,
            scale: input.scale,
            transform: input.transform,
        }
        .change(&mut transform, input.relative)?;
        transform
    };
    apply(cx, id, |id| Command::SetTransform { id, transform })
}

/// Applies a command whose target has the field `id`.
fn apply(
    cx: &mut EditContext,
    id: String,
    command: impl FnOnce(String) -> Command,
) -> Result<Target> {
    cx.apply_command(command(id.clone()))?;
    Ok(Target { id })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetActiveCamera {
    /// A camera entity. Without it no camera is active.
    id: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct ActiveCamera {
    /// Null if no camera is active.
    id: Option<String>,
}

fn set_active_camera(cx: &mut EditContext, input: SetActiveCamera) -> Result<ActiveCamera> {
    let id = input.id;
    if let Some(id) = &id {
        require_entity(cx.scene(), "/id", id)?;
    }
    cx.apply_command(Command::SetActiveCamera { id: id.clone() })?;
    Ok(ActiveCamera { id })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Advance {
    /// The time step in seconds, from 0.
    #[schemars(range(min = 0))]
    seconds: f64,
}

#[derive(Serialize, JsonSchema)]
struct Advanced {
    /// The new scene time in seconds.
    time_seconds: f64,
}

fn advance(cx: &mut EditContext, input: Advance) -> Result<Advanced> {
    let seconds = input.seconds;
    cx.apply_command(Command::Advance { seconds })?;
    Ok(Advanced {
        time_seconds: cx.scene().time_seconds,
    })
}

// ---- material, door, annotation ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetMaterial {
    /// The material. A new ID has 1 to 128 of A-Z a-z 0-9 _ -
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// Linear red, green, blue and opacity, each from 0 to 1.
    #[schemars(inner(range(min = 0, max = 1)))]
    base_color: [f64; 4],
    /// From 0 (mirror) to 1 (matt).
    #[schemars(range(min = 0, max = 1))]
    roughness: f64,
    /// From 0 (not a metal) to 1 (metal).
    #[schemars(range(min = 0, max = 1))]
    metallic: f64,
}

fn set_material(cx: &mut EditContext, input: SetMaterial) -> Result<Target> {
    check_new_id("/id", &input.id)?;
    let material = Material {
        base_color: input.base_color,
        roughness: input.roughness,
        metallic: input.metallic,
    };
    let scene = cx.scene();
    if scene.material_graphs.contains_key(&input.id) {
        let mut trial_materials = scene.materials.clone();
        trial_materials.insert(input.id.clone(), material.clone());
        let mut trial_graphs = scene.material_graphs.clone();
        trial_graphs.remove(&input.id);
        for (other_id, other_def) in &trial_graphs {
            if matches!(
                other_def,
                crate::material_graph::MaterialDef::Instance { .. }
            ) {
                crate::material_graph::resolve_material(&trial_materials, &trial_graphs, other_id)?;
            }
        }
    }
    apply(cx, input.id, |id| Command::SetMaterial { id, material })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateDoor {
    /// The new ID: 1 to 128 of A-Z a-z 0-9 _ -
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// The entity that turns about its origin. It gets the closed rotation.
    entity: String,
    /// Unit quaternion x, y, z, w.
    closed_rotation: Rotation,
    /// Unit quaternion x, y, z, w.
    open_rotation: Rotation,
    /// The time from closed to open in seconds, above 0.
    #[schemars(extend("exclusiveMinimum" = 0))]
    duration_seconds: f64,
}

fn create_door(cx: &mut EditContext, input: CreateDoor) -> Result<Target> {
    check_new_id("/id", &input.id)?;
    check_rotation("/closed_rotation", &input.closed_rotation)?;
    check_rotation("/open_rotation", &input.open_rotation)?;
    apply(cx, input.id, |id| Command::CreateDoor {
        id,
        entity: input.entity,
        closed_rotation: input.closed_rotation,
        open_rotation: input.open_rotation,
        duration_seconds: input.duration_seconds,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetDoorDuration {
    /// The door.
    id: String,
    /// The time from closed to open in seconds, above 0.
    #[schemars(extend("exclusiveMinimum" = 0))]
    duration_seconds: f64,
}

fn set_door_duration(cx: &mut EditContext, input: SetDoorDuration) -> Result<Target> {
    let duration_seconds = input.duration_seconds;
    apply(cx, input.id, |id| Command::SetDoorDuration {
        id,
        duration_seconds,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TriggerDoor {
    /// The door.
    id: String,
    /// True to open it, false to close it.
    open: bool,
}

fn trigger_door(cx: &mut EditContext, input: TriggerDoor) -> Result<Target> {
    let open = input.open;
    apply(cx, input.id, |id| Command::TriggerDoor { id, open })
}

/// Maximum number of Unicode scalar values permitted in one annotation.
pub const MAX_ANNOTATION_CHARS: usize = 2000;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Annotate {
    /// The note. Needs non-whitespace characters and at most 2,000 characters.
    #[schemars(length(min = 1))]
    text: String,
    /// A point in world space, in metres.
    #[serde(default)]
    position: [f64; 3],
    /// The entity that the note is about.
    entity: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct Annotated {
    /// The position in the list of annotations.
    index: usize,
}

fn annotate(cx: &mut EditContext, input: Annotate) -> Result<Annotated> {
    let scene = cx.scene();
    if let Some(entity) = &input.entity {
        require_entity(scene, "/entity", entity)?;
    }
    if input.text.trim().is_empty() {
        return Err(invalid("/text", "the note has no text"));
    }
    let char_count = input.text.chars().count();
    if char_count > MAX_ANNOTATION_CHARS {
        return Err(Error::new(
            Code::AnnotationTooLong,
            "/text",
            format!(
                "annotation text has {char_count} characters and the limit is {MAX_ANNOTATION_CHARS}"
            ),
        )
        .hint("shorten the text to 2,000 characters or fewer"));
    }
    if !input.position.iter().all(|v| v.is_finite()) {
        return Err(invalid("/position", "position coordinates must be finite"));
    }
    let annotation = Annotation {
        entity: input.entity,
        position: input.position,
        text: input.text,
    };
    let index = scene.annotations.len();
    cx.apply_command(Command::Annotate { annotation })?;
    Ok(Annotated { index })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListAnnotations {
    /// Only return annotations attached to this entity ID.
    entity: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct AnnotationEntry {
    /// 0-based position in `annotations`.
    index: usize,
    /// World-space position in metres.
    position: [f64; 3],
    /// Attached entity ID, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    entity: Option<String>,
    /// Note text.
    text: String,
}

#[derive(Serialize, JsonSchema)]
struct ListedAnnotations {
    /// Total number of returned annotations.
    total: usize,
    /// Ordered annotations.
    annotations: Vec<AnnotationEntry>,
}

fn list_annotations(cx: &mut QueryContext, input: ListAnnotations) -> Result<ListedAnnotations> {
    let scene = cx.scene()?;
    if let Some(entity) = &input.entity {
        require_entity(scene, "/entity", entity)?;
    }
    let annotations: Vec<AnnotationEntry> = scene
        .annotations
        .iter()
        .enumerate()
        .filter(|(_, note)| match &input.entity {
            Some(target) => note.entity.as_deref() == Some(target.as_str()),
            None => true,
        })
        .map(|(index, note)| AnnotationEntry {
            index,
            position: note.position,
            entity: note.entity.clone(),
            text: note.text.clone(),
        })
        .collect();
    Ok(ListedAnnotations {
        total: annotations.len(),
        annotations,
    })
}
