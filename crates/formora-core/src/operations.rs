//! The operations that need only the scene, and `ops.*`. See `docs/operations.md`.
use crate::error::{Code, Error, quoted};
use crate::operation::{
    EditContext, Effect, Example, Operation, ProjectUse, QueryContext, RegistrationError, Registry,
    Result,
};
use crate::scene::{
    Annotation, Command, Entity, EntityKind, Geometry, Material, Rotation, Transform, check_new_id,
    unit_rotation, unknown_entity, unknown_mesh,
};
use crate::transforms::{EulerOrder, from_euler};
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
            "Create an entity: empty, cube, plane, mesh, camera or light",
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
        Operation::edit("scene.delete", "Delete an entity without children", delete)
            .example_after([cube()], json!({"id": "box"})),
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
    ] {
        registry.add(operation)?;
    }
    for operation in crate::project::operations::operations() {
        registry.add(operation)?;
    }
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
    /// Fields that are left out keep the value of `transform`.
    fn change(self, transform: &mut Transform) -> Result<()> {
        if let Some(whole) = self.transform {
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
            transform.translation = translation;
        }
        if let Some(rotation) = self.rotation {
            check_rotation("/rotation", &rotation)?;
            transform.rotation = rotation.into();
        }
        if let Some(degrees) = self.rotation_euler_degrees {
            let radians = degrees.map(f64::to_radians);
            transform.rotation = from_euler(radians, EulerOrder::Xyz).to_array().into();
        }
        if let Some(scale) = self.scale {
            transform.scale = scale;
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
    use Kind::{Camera, Cube, Light, Mesh, Plane};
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
    let scene = cx.scene_mut();
    if let Some(parent) = &input.parent {
        if !scene.entities.contains_key(parent) {
            return Err(unknown_entity("/parent", parent));
        }
    }
    if let Some(material) = &input.material {
        if !scene.materials.contains_key(material) {
            let message = format!("there is no material {}", quoted(material));
            return Err(Error::new(Code::MaterialNotFound, "/material", message)
                .hint("make it with material.set"));
        }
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
    };
    let mut transform = Transform::default();
    Placement {
        translation: input.translation,
        rotation: input.rotation,
        rotation_euler_degrees: input.rotation_euler_degrees,
        scale: input.scale,
        transform: input.transform,
    }
    .change(&mut transform)?;
    let id = input.id;
    Command::CreateEntity {
        id: id.clone(),
        entity: Entity {
            name: input.name.unwrap_or_else(|| id.clone()),
            parent: input.parent,
            transform,
            content,
        },
    }
    .apply(scene)?;
    Ok(Target { id })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetTransform {
    /// The entity to place. Fields that are left out keep their value.
    id: String,
    /// Position in metres, relative to the parent.
    translation: Option<[f64; 3]>,
    /// Unit quaternion x, y, z, w. It replaces every stored rotation channel.
    rotation: Option<Rotation>,
    /// Degrees about the fixed X, then Y, then Z axis of the parent. Not together with rotation.
    rotation_euler_degrees: Option<[f64; 3]>,
    /// Factors along x, y, z.
    scale: Option<[f64; 3]>,
    /// The complete stored placement in metres and radians, in place of the other placement fields.
    transform: Option<Transform>,
}

fn set_transform(cx: &mut EditContext, input: SetTransform) -> Result<Target> {
    let id = input.id;
    let Some(entity) = cx.scene().entities.get(&id) else {
        return Err(unknown_entity("/id", &id));
    };
    let mut transform = entity.transform.clone();
    Placement {
        translation: input.translation,
        rotation: input.rotation,
        rotation_euler_degrees: input.rotation_euler_degrees,
        scale: input.scale,
        transform: input.transform,
    }
    .change(&mut transform)?;
    apply(cx, id, |id| Command::SetTransform { id, transform })
}

/// Applies a command whose target has the field `id`.
fn apply(
    cx: &mut EditContext,
    id: String,
    command: impl FnOnce(String) -> Command,
) -> Result<Target> {
    command(id.clone()).apply(cx.scene_mut())?;
    Ok(Target { id })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Delete {
    /// The entity. Nothing may refer to it: no child, door, note or active camera.
    id: String,
}

fn delete(cx: &mut EditContext, input: Delete) -> Result<Target> {
    apply(cx, input.id, |id| Command::DeleteEntity { id })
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
        if !cx.scene().entities.contains_key(id) {
            return Err(unknown_entity("/id", id));
        }
    }
    Command::SetActiveCamera { id: id.clone() }.apply(cx.scene_mut())?;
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
    Command::Advance { seconds }.apply(cx.scene_mut())?;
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

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Annotate {
    /// The note. It needs more than spaces.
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
    let scene = cx.scene_mut();
    if let Some(entity) = &input.entity {
        if !scene.entities.contains_key(entity) {
            return Err(unknown_entity("/entity", entity));
        }
    }
    if input.text.trim().is_empty() {
        return Err(invalid("/text", "the note has no text"));
    }
    let annotation = Annotation {
        entity: input.entity,
        position: input.position,
        text: input.text,
    };
    let index = scene.annotations.len();
    Command::Annotate { annotation }.apply(scene)?;
    Ok(Annotated { index })
}
