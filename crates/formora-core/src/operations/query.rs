//! `scene.query`. See `docs/scene.md#scenequery`.
use super::{invalid, require_collection, require_entity, require_material};
use crate::error::{Code, Error, quoted};
use crate::evaluated::{Rows, rows};
use crate::json::pointer;
use crate::operation::{QueryContext, Registry, Result, scene_invalid};
use crate::references::{self, Named, Referrer};
use crate::scene::{
    Entity, EntityKind, Geometry, Material, Scene, Transform, unknown_mesh, valid_id,
};
use crate::transforms::world_matrices_validated;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const DEFAULT_LIMIT: usize = 100;
const FILTERS: &str = "the filters are kind, name, collection, parent, material, mesh, \
                       instance_of, bounds and referenced_by";

/// What kind of scene item to operate on.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum KindOf {
    #[default]
    Entities,
    Meshes,
    Materials,
    Collections,
}

impl KindOf {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Entities => "entities",
            Self::Meshes => "meshes",
            Self::Materials => "materials",
            Self::Collections => "collections",
        }
    }

    const fn named(self) -> Named {
        match self {
            Self::Entities => Named::Entity,
            Self::Meshes => Named::Mesh,
            Self::Materials => Named::Material,
            Self::Collections => Named::Collection,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Query {
    /// What to query: entities (default), meshes, materials or collections.
    #[serde(default)]
    of: KindOf,
    /// Filters. An item is found if it passes all of them. Without them all are found.
    #[serde(rename = "where")]
    filters: Option<Filters>,
    /// What each item has. Default depends on of. id is always there.
    fields: Option<Vec<Field>>,
    /// The most items of one page. The default is 100.
    #[schemars(range(min = 1, max = 1000))]
    limit: Option<usize>,
    /// The next_cursor of the page before. It is valid as long as the project does not change.
    cursor: Option<String>,
}

fn present<'de, D, T>(deserializer: D) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Default, Deserialize, JsonSchema)]
pub(super) struct Filters {
    /// Entities of this kind. Cubes and planes are of the kind mesh. Only for entities.
    kind: Option<KindName>,
    /// The whole name (entities) or ID (meshes, materials, collections): * is any text, ? is one character. Case counts.
    #[schemars(length(max = 256))]
    name: Option<String>,
    /// Members of this collection. Only for entities.
    collection: Option<String>,
    /// Direct children of this entity, or null for roots. Only for entities.
    #[serde(default, deserialize_with = "present")]
    parent: Option<Option<String>>,
    /// Entities with this material (or in a slot of their mesh), or meshes with it in a slot.
    material: Option<String>,
    /// Entities that use this mesh asset. Only for entities.
    mesh: Option<String>,
    /// Collection-instance entities showing this collection (not its members). Only for entities.
    instance_of: Option<String>,
    /// Entities whose world bounds intersect this box. Touching counts. Only for entities.
    bounds: Option<Bounds>,
    /// What this refers to: entity/ID, mesh/ID, collection/ID, door/ID, annotation/N or active_camera.
    referenced_by: Option<String>,
    /// Refused by the operation, with the names of the filters. The schema cannot list them.
    #[serde(flatten)]
    unknown: BTreeMap<String, Value>,
}

/// A box with sides along the world axes, in metres.
#[derive(Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Bounds {
    /// The lowest corner.
    min: [f64; 3],
    /// The highest corner.
    max: [f64; 3],
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Field {
    Id,
    Name,
    Kind,
    Parent,
    Collections,
    ReferencedBy,
    Material,
    Transform,
    WorldMatrix,
    WorldBounds,
    Visible,
    Entities,
}

impl Field {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Id => "id",
            Self::Name => "name",
            Self::Kind => "kind",
            Self::Parent => "parent",
            Self::Collections => "collections",
            Self::ReferencedBy => "referenced_by",
            Self::Material => "material",
            Self::Transform => "transform",
            Self::WorldMatrix => "world_matrix",
            Self::WorldBounds => "world_bounds",
            Self::Visible => "visible",
            Self::Entities => "entities",
        }
    }

    const fn allowed_for(self, of: KindOf) -> bool {
        match of {
            KindOf::Entities => !matches!(self, Self::Visible | Self::Entities),
            KindOf::Meshes => matches!(self, Self::Id | Self::ReferencedBy),
            KindOf::Materials => matches!(self, Self::Id | Self::ReferencedBy | Self::Material),
            KindOf::Collections => {
                matches!(
                    self,
                    Self::Id | Self::ReferencedBy | Self::Visible | Self::Entities
                )
            }
        }
    }
}

fn default_fields(of: KindOf) -> Vec<Field> {
    match of {
        KindOf::Entities => vec![Field::Name, Field::Kind, Field::Parent],
        KindOf::Meshes | KindOf::Materials => vec![Field::ReferencedBy],
        KindOf::Collections => vec![Field::Visible, Field::ReferencedBy],
    }
}

fn allowed_fields_hint(of: KindOf) -> &'static str {
    match of {
        KindOf::Entities => {
            "entities support id, name, kind, parent, collections, referenced_by, material, transform, world_matrix and world_bounds"
        }
        KindOf::Meshes => "meshes support id and referenced_by",
        KindOf::Materials => "materials support id, referenced_by and material",
        KindOf::Collections => "collections support id, referenced_by, visible and entities",
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum KindName {
    Empty,
    Mesh,
    Camera,
    Light,
    Instance,
}

impl KindName {
    fn of(content: &EntityKind) -> Self {
        match content {
            EntityKind::Empty => Self::Empty,
            EntityKind::Mesh { .. } => Self::Mesh,
            EntityKind::Camera { .. } => Self::Camera,
            EntityKind::Light { .. } => Self::Light,
            EntityKind::Instance { .. } => Self::Instance,
        }
    }
}

#[derive(Serialize, JsonSchema)]
struct OwnMaterial {
    id: String,
    #[serde(flatten)]
    material: Material,
}

/// One item with the fields that the call asked for.
#[derive(Serialize, JsonSchema)]
struct Item {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<KindName>,
    /// Null for a root.
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<Option<String>>,
    /// The IDs of its collections.
    #[serde(skip_serializing_if = "Option::is_none")]
    collections: Option<Vec<String>>,
    /// What refers to it.
    #[serde(skip_serializing_if = "Option::is_none")]
    referenced_by: Option<Vec<String>>,
    /// Its own material (or null for an entity), or the material itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    material: Option<Option<OwnMaterial>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transform: Option<Transform>,
    /// Four rows, in metres.
    #[serde(skip_serializing_if = "Option::is_none")]
    world_matrix: Option<Rows>,
    /// Around the vertices of its geometry, of all copies for an instance. Null without any.
    #[serde(skip_serializing_if = "Option::is_none")]
    world_bounds: Option<Option<Bounds>>,
    /// Whether the collection is visible.
    #[serde(skip_serializing_if = "Option::is_none")]
    visible: Option<bool>,
    /// The member entity IDs of the collection.
    #[serde(skip_serializing_if = "Option::is_none")]
    entities: Option<Vec<String>>,
}

impl Item {
    fn bare(id: String) -> Self {
        Self {
            id,
            name: None,
            kind: None,
            parent: None,
            collections: None,
            referenced_by: None,
            material: None,
            transform: None,
            world_matrix: None,
            world_bounds: None,
            visible: None,
            entities: None,
        }
    }
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Found {
    /// The items of this page, in the order of the bytes of their IDs.
    items: Vec<Item>,
    /// The number of all matches, also those of other pages.
    total: usize,
    /// The cursor of the next page, or null after the last one.
    next_cursor: Option<String>,
}

pub(super) fn query(cx: &mut QueryContext, input: Query) -> Result<Found> {
    let scene = cx.scene()?;
    let of = input.of;
    let filters = input.filters.unwrap_or_default();
    check_filters(scene, of, &filters)?;
    let after = input
        .cursor
        .as_deref()
        .map(|cursor| after_cursor(cursor, scene.revision))
        .transpose()?;
    let fields = match input.fields {
        Some(fields) => {
            check_fields(of, &fields)?;
            fields
        }
        None => default_fields(of),
    };
    let limit = input.limit.unwrap_or(DEFAULT_LIMIT);
    match of {
        KindOf::Entities => query_entities(scene, cx.registry(), &filters, &fields, after, limit),
        KindOf::Meshes | KindOf::Materials | KindOf::Collections => {
            query_other(scene, of, &filters, &fields, after, limit)
        }
    }
}

/// Returns all IDs of `of` matching `filters`, sorted by bytes. Used by `scene.rename_many`.
pub(super) fn matching_ids(
    scene: &Scene,
    registry: &Registry,
    of: KindOf,
    filters: &Filters,
) -> Result<Vec<String>> {
    check_filters(scene, of, filters)?;
    match of {
        KindOf::Entities => {
            let evaluated = filters
                .bounds
                .is_some()
                .then(|| registry.evaluate(scene))
                .transpose()?;
            let found = filter_entities(scene, filters, evaluated.as_ref())?;
            Ok(found.into_iter().map(|(id, _, _)| id.clone()).collect())
        }
        KindOf::Meshes | KindOf::Materials | KindOf::Collections => {
            let found = filter_other(scene, of, filters)?;
            Ok(found.into_iter().map(str::to_owned).collect())
        }
    }
}

fn filter_entities<'a>(
    scene: &'a Scene,
    filters: &Filters,
    evaluated: Option<&crate::evaluated::EvaluatedScene>,
) -> Result<Vec<(&'a String, &'a Entity, Option<Bounds>)>> {
    let bounds_of = |id: &str| -> Result<Option<Bounds>> {
        let found = evaluated.map(|scene| scene.world_bounds(id));
        let found = found.transpose()?.flatten();
        Ok(found.map(|[min, max]| Bounds { min, max }))
    };
    let referred = filters
        .referenced_by
        .as_deref()
        .map(|referrer| referred(scene, KindOf::Entities, referrer))
        .transpose()?;
    let pattern: Option<Vec<char>> = filters.name.as_deref().map(|name| name.chars().collect());
    let members = filters
        .collection
        .as_deref()
        .map(|id| &scene.collections[id].entities);
    let mut found = Vec::new();
    for (id, entity) in &scene.entities {
        let passes = filters
            .kind
            .is_none_or(|kind| kind == KindName::of(&entity.content))
            && pattern
                .as_ref()
                .is_none_or(|pattern| matches_name(pattern, &entity.name))
            && members.is_none_or(|members| members.contains(id))
            && filters
                .parent
                .as_ref()
                .is_none_or(|parent| entity.parent == *parent)
            && filters.mesh.as_deref().is_none_or(|wanted| {
                matches!(
                    &entity.content,
                    EntityKind::Mesh {
                        geometry: Geometry::Asset { id },
                        ..
                    } if id == wanted
                )
            })
            && filters.instance_of.as_deref().is_none_or(|wanted| {
                matches!(
                    &entity.content,
                    EntityKind::Instance { collection } if collection == wanted
                )
            })
            && referred
                .as_ref()
                .is_none_or(|referred| referred.contains(id.as_str()));
        if !passes {
            continue;
        }
        if let Some(material) = &filters.material {
            if !shows(scene, entity, material)? {
                continue;
            }
        }
        let bounds = if let Some(wanted) = filters.bounds {
            let intersects = |found: Bounds| {
                (0..3).all(|i| found.min[i] <= wanted.max[i] && found.max[i] >= wanted.min[i])
            };
            let found = bounds_of(id)?;
            if !found.is_some_and(intersects) {
                continue;
            }
            found
        } else {
            None
        };
        found.push((id, entity, bounds));
    }
    Ok(found)
}

fn filter_other<'a>(scene: &'a Scene, of: KindOf, filters: &Filters) -> Result<Vec<&'a str>> {
    let referred = filters
        .referenced_by
        .as_deref()
        .map(|referrer| referred(scene, of, referrer))
        .transpose()?;
    let pattern: Option<Vec<char>> = filters.name.as_deref().map(|name| name.chars().collect());
    let keys: Vec<&'a str> = match of {
        KindOf::Meshes => scene.mesh_assets.keys().map(String::as_str).collect(),
        KindOf::Materials => scene.materials.keys().map(String::as_str).collect(),
        KindOf::Collections => scene.collections.keys().map(String::as_str).collect(),
        KindOf::Entities => unreachable!(),
    };
    let mut found = Vec::new();
    for id in keys {
        let passes = pattern
            .as_ref()
            .is_none_or(|pattern| matches_name(pattern, id))
            && referred
                .as_ref()
                .is_none_or(|referred| referred.contains(id));
        if !passes {
            continue;
        }
        if of == KindOf::Meshes {
            if let Some(material) = &filters.material {
                let mut slots = scene.mesh(id)?.material_slots.iter().flatten();
                if !slots.any(|slot| slot == material) {
                    continue;
                }
            }
        }
        found.push(id);
    }
    Ok(found)
}

fn query_entities(
    scene: &Scene,
    registry: &Registry,
    filters: &Filters,
    fields: &[Field],
    after: Option<&str>,
    limit: usize,
) -> Result<Found> {
    let asked = |field| fields.contains(&field);
    // Meshes are read only for what needs them.
    let evaluated = (filters.bounds.is_some() || asked(Field::WorldBounds))
        .then(|| registry.evaluate(scene))
        .transpose()?;
    let bounds_of = |id: &str| -> Result<Option<Bounds>> {
        let found = evaluated.as_ref().map(|scene| scene.world_bounds(id));
        let found = found.transpose()?.flatten();
        Ok(found.map(|[min, max]| Bounds { min, max }))
    };
    let found = filter_entities(scene, filters, evaluated.as_ref())?;
    let total = found.len();
    let start = after.map_or(0, |after| {
        found.partition_point(|(id, _, _)| id.as_str() <= after)
    });
    let page = &found[start..start + limit.min(total - start)];
    let next_cursor = page
        .last()
        .filter(|_| start + page.len() < total)
        .map(|(id, _, _)| format!("{}:{id}", scene.revision));

    let world = asked(Field::WorldMatrix)
        .then(|| world_matrices_validated(scene))
        .transpose()
        .map_err(scene_invalid)?;
    let mut referrers =
        asked(Field::ReferencedBy).then(|| references::of_kind(scene, Named::Entity));
    let mut items = Vec::with_capacity(page.len());
    for (id, entity, cached_bounds) in page {
        let material = match &entity.content {
            EntityKind::Mesh { material, .. } => material.as_ref(),
            _ => None,
        };
        let collections = || {
            let holding = scene.collections.iter();
            let holding = holding.filter(|(_, c)| c.entities.contains(*id));
            holding.map(|(id, _)| id.clone()).collect()
        };
        let referenced_by = referrers.as_mut().map(|referrers| {
            let found = referrers.remove(id.as_str()).unwrap_or_default();
            found.into_iter().collect()
        });
        let mut item = Item::bare((*id).clone());
        item.name = asked(Field::Name).then(|| entity.name.clone());
        item.kind = asked(Field::Kind).then(|| KindName::of(&entity.content));
        item.parent = asked(Field::Parent).then(|| entity.parent.clone());
        item.collections = asked(Field::Collections).then(collections);
        item.referenced_by = referenced_by;
        item.material = asked(Field::Material).then(|| {
            material.map(|id| OwnMaterial {
                id: id.clone(),
                material: scene.materials[id].clone(),
            })
        });
        item.transform = asked(Field::Transform).then(|| entity.transform.clone());
        item.world_matrix = world.as_ref().map(|world| rows(world[*id]));
        item.world_bounds = asked(Field::WorldBounds)
            .then(|| match cached_bounds {
                Some(bounds) => Ok(Some(*bounds)),
                None => bounds_of(id),
            })
            .transpose()?;
        items.push(item);
    }
    Ok(Found {
        items,
        total,
        next_cursor,
    })
}

fn query_other(
    scene: &Scene,
    of: KindOf,
    filters: &Filters,
    fields: &[Field],
    after: Option<&str>,
    limit: usize,
) -> Result<Found> {
    let asked = |field| fields.contains(&field);
    let found = filter_other(scene, of, filters)?;
    let total = found.len();
    let start = after.map_or(0, |after| found.partition_point(|id| *id <= after));
    let page = &found[start..start + limit.min(total - start)];
    let next_cursor = page
        .last()
        .filter(|_| start + page.len() < total)
        .map(|id| format!("{}:{id}", scene.revision));

    let mut referrers = if asked(Field::ReferencedBy) {
        Some(match of {
            KindOf::Materials => references::of_materials(scene)?,
            KindOf::Meshes | KindOf::Collections => references::of_kind(scene, of.named()),
            KindOf::Entities => unreachable!(),
        })
    } else {
        None
    };

    let mut items = Vec::with_capacity(page.len());
    for &id in page {
        let mut item = Item::bare(id.to_owned());
        item.referenced_by = referrers.as_mut().map(|referrers| {
            let found = referrers.remove(id).unwrap_or_default();
            found.into_iter().collect()
        });
        if of == KindOf::Materials && asked(Field::Material) {
            item.material = Some(Some(OwnMaterial {
                id: id.to_owned(),
                material: scene.materials[id].clone(),
            }));
        }
        if of == KindOf::Collections {
            let collection = &scene.collections[id];
            item.visible = asked(Field::Visible).then_some(collection.visible);
            item.entities =
                asked(Field::Entities).then(|| collection.entities.iter().cloned().collect());
        }
        items.push(item);
    }
    Ok(Found {
        items,
        total,
        next_cursor,
    })
}

fn check_fields(of: KindOf, fields: &[Field]) -> Result<()> {
    for (i, &field) in fields.iter().enumerate() {
        if !field.allowed_for(of) {
            let message = format!(
                "the field {} does not apply to {}",
                field.as_str(),
                of.as_str()
            );
            return Err(invalid(&format!("/fields/{i}"), message).hint(allowed_fields_hint(of)));
        }
    }
    Ok(())
}

/// Refuses a filter that is unknown, inapplicable to `of`, or names something that is not there.
pub(super) fn check_filters(scene: &Scene, of: KindOf, filters: &Filters) -> Result<()> {
    if let Some(name) = filters.unknown.keys().next() {
        let message = format!("there is no filter {}", quoted(name));
        let path = pointer("/where", name);
        return Err(Error::new(Code::InputUnknownField, path, message).hint(FILTERS));
    }
    let only_entities = |present: bool, name: &str| -> Result<()> {
        if present && of != KindOf::Entities {
            let message = format!("the filter {name} is only for entities");
            return Err(invalid(&format!("/where/{name}"), message));
        }
        Ok(())
    };
    only_entities(filters.kind.is_some(), "kind")?;
    only_entities(filters.collection.is_some(), "collection")?;
    only_entities(filters.parent.is_some(), "parent")?;
    only_entities(filters.mesh.is_some(), "mesh")?;
    only_entities(filters.instance_of.is_some(), "instance_of")?;
    only_entities(filters.bounds.is_some(), "bounds")?;
    if filters.material.is_some() && !matches!(of, KindOf::Entities | KindOf::Meshes) {
        let message = "the filter material is only for entities and meshes";
        return Err(invalid("/where/material", message));
    }
    if let Some(id) = &filters.collection {
        require_collection(scene, "/where/collection", id)?;
    }
    if let Some(id) = &filters.instance_of {
        require_collection(scene, "/where/instance_of", id)?;
    }
    if let Some(Some(id)) = &filters.parent {
        require_entity(scene, "/where/parent", id)?;
    }
    if let Some(id) = &filters.material {
        require_material(scene, "/where/material", id)?;
    }
    if let Some(id) = &filters.mesh {
        if !scene.mesh_assets.contains_key(id) {
            return Err(unknown_mesh("/where/mesh", id));
        }
    }
    if let Some(Bounds { min, max }) = filters.bounds {
        if (0..3).any(|i| min[i] > max[i]) {
            return Err(invalid("/where/bounds", "min is above max"));
        }
    }
    Ok(())
}

/// The ID after which the page starts. A cursor is `REVISION:ID`.
fn after_cursor(cursor: &str, revision: u64) -> Result<&str> {
    let parts = cursor
        .split_once(':')
        .filter(|(_, id)| valid_id(id))
        .and_then(|(made, id)| Some((made.parse::<u64>().ok()?, id)));
    let Some((made, id)) = parts else {
        let message = format!("{} is not a cursor", quoted(cursor));
        return Err(invalid("/cursor", message));
    };
    if made != revision {
        let message = format!("the cursor is of the revision {made}, not {revision}");
        return Err(Error::new(Code::RevisionConflict, "/cursor", message)
            .hint("start again without cursor"));
    }
    Ok(id)
}

/// The items of `of` that the referrer `text` refers to.
fn referred<'a>(scene: &'a Scene, of: KindOf, text: &str) -> Result<BTreeSet<&'a str>> {
    const PATH: &str = "/where/referenced_by";
    let wanted = match text.split_once('/') {
        None if text == "active_camera" => Some(Referrer::ActiveCamera),
        Some(("entity", id)) if !id.is_empty() => {
            require_entity(scene, PATH, id)?;
            Some(Referrer::Entity(id))
        }
        Some(("mesh", id)) if !id.is_empty() => {
            if !scene.mesh_assets.contains_key(id) {
                return Err(unknown_mesh(PATH, id));
            }
            Some(Referrer::Mesh(id))
        }
        Some(("collection", id)) if !id.is_empty() => {
            require_collection(scene, PATH, id)?;
            Some(Referrer::Collection(id))
        }
        Some(("door", id)) if !id.is_empty() => {
            if !scene.doors.contains_key(id) {
                let message = format!("there is no door {}", quoted(id));
                return Err(Error::new(Code::DoorNotFound, PATH, message));
            }
            Some(Referrer::Door(id))
        }
        Some(("physics_joint", id)) if !id.is_empty() => {
            if !scene.physics_joints.contains_key(id) {
                let message = format!("there is no physics joint {}", quoted(id));
                return Err(Error::new(Code::PhysicsJointNotFound, PATH, message));
            }
            Some(Referrer::PhysicsJoint(id))
        }
        Some(("game_end_condition", id)) if !id.is_empty() => {
            if !scene.game.rules.end_conditions.contains_key(id) {
                let message = format!("there is no game end condition {}", quoted(id));
                return Err(Error::new(Code::InputInvalid, PATH, message));
            }
            Some(Referrer::GameEndCondition(id))
        }
        Some(("state_machine", id)) if !id.is_empty() => {
            if !scene.game.state_machines.contains_key(id) {
                let message = format!("there is no state machine {}", quoted(id));
                return Err(Error::new(Code::InputInvalid, PATH, message));
            }
            Some(Referrer::StateMachine(id))
        }
        Some(("camera_rig", id)) if !id.is_empty() => {
            if scene
                .game
                .components
                .get(id)
                .is_none_or(|c| c.camera_rig.is_none())
            {
                let message = format!("there is no camera rig {}", quoted(id));
                return Err(Error::new(Code::InputInvalid, PATH, message));
            }
            Some(Referrer::CameraRig(id))
        }
        Some(("annotation", index)) => index
            .parse()
            .ok()
            .filter(|index| *index < scene.annotations.len())
            .map(Referrer::Annotation),
        Some(("action", id)) if !id.is_empty() => {
            if !scene.actions.contains_key(id) {
                let message = format!("there is no action {}", quoted(id));
                return Err(Error::new(Code::AnimActionNotFound, PATH, message));
            }
            Some(Referrer::Action(id))
        }
        Some(("driver", target)) if !target.is_empty() => {
            if !scene.drivers.contains_key(target) {
                let message = format!("there is no driver on {}", quoted(target));
                return Err(Error::new(Code::AnimTargetNotFound, PATH, message));
            }
            Some(Referrer::Driver(target))
        }
        _ => None,
    };
    let Some(wanted) = wanted else {
        let message = format!("{} names no referrer", quoted(text));
        return Err(invalid(PATH, message).hint(
            "use entity/ID, mesh/ID, collection/ID, door/ID, physics_joint/ID, game_end_condition/ID, state_machine/ID, camera_rig/ID, action/ID, driver/POINTER, annotation/N or active_camera",
        ));
    };
    let target = of.named();
    let mut found = BTreeSet::new();
    if let Referrer::Mesh(mesh_id) = wanted {
        if target == Named::Material {
            let mesh = scene.mesh(mesh_id)?;
            for material in mesh.material_slots.iter().flatten() {
                found.insert(material.as_str());
            }
        }
        return Ok(found);
    }
    references::each(scene, |from, named, name| {
        if named == target && from == wanted {
            found.insert(name);
        }
    });
    Ok(found)
}

/// Whether `entity` has the material, as its own or else in a slot of its mesh.
fn shows(scene: &Scene, entity: &Entity, wanted: &str) -> Result<bool> {
    Ok(match &entity.content {
        EntityKind::Mesh {
            material: Some(own),
            ..
        } => own == wanted,
        EntityKind::Mesh {
            geometry: Geometry::Asset { id },
            material: None,
        } => {
            let mut slots = scene.mesh(id)?.material_slots.iter().flatten();
            slots.any(|slot| slot == wanted)
        }
        _ => false,
    })
}

/// Whether the whole name fits the pattern. The time grows with the length of one times the
/// length of the other at most: only the last `*` is ever tried again.
fn matches_name(pattern: &[char], name: &str) -> bool {
    let name: Vec<char> = name.chars().collect();
    let (mut at, mut read) = (0, 0);
    // The place of the last `*`, and how much of the name it has taken.
    let mut star = None;
    while read < name.len() {
        match pattern.get(at) {
            Some('*') => {
                star = Some((at, read));
                at += 1;
            }
            Some(&wanted) if wanted == '?' || wanted == name[read] => {
                at += 1;
                read += 1;
            }
            _ => {
                let Some((place, taken)) = star else {
                    return false;
                };
                star = Some((place, taken + 1));
                (at, read) = (place + 1, taken + 1);
            }
        }
    }
    pattern[at..].iter().all(|wanted| *wanted == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_fits_the_whole_name_or_not_at_all() {
        let fits =
            |pattern: &str, name: &str| matches_name(&pattern.chars().collect::<Vec<_>>(), name);
        for (pattern, name) in [
            ("", ""),
            ("*", ""),
            ("**", "a"),
            ("a*b*c", "axxbyybzzc"),
            ("*ab", "aab"),
            ("a?c", "a*c"),
            ("*", "a*b"),
            ("??", "椅子"),
        ] {
            assert!(fits(pattern, name), "{pattern:?} {name:?}");
        }
        for (pattern, name) in [
            ("", "a"),
            ("?", ""),
            ("a", "A"),
            ("a*c", "abcd"),
            ("*ab", "aba"),
            ("a?c", "ac"),
        ] {
            assert!(!fits(pattern, name), "{pattern:?} {name:?}");
        }
    }
}
