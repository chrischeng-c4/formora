//! `scene.query`. See `docs/scene.md#scenequery`.
use super::{invalid, require_collection, require_entity, require_material};
use crate::error::{Code, Error, quoted};
use crate::evaluated::{Rows, rows};
use crate::json::pointer;
use crate::operation::{QueryContext, Result, scene_invalid};
use crate::references::{self, Named, Referrer};
use crate::scene::{Entity, EntityKind, Geometry, Material, Scene, Transform, valid_id};
use crate::transforms::world_matrices_validated;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const DEFAULT_LIMIT: usize = 100;
const FILTERS: &str = "the filters are kind, name, collection, parent, material, bounds \
                       and referenced_by";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Query {
    /// Filters. An entity is found if it passes all of them. Without them all are found.
    #[serde(rename = "where")]
    filters: Option<Filters>,
    /// What each item has. The default is id, name, kind and parent. id is always there.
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
struct Filters {
    /// Entities of this kind. Cubes and planes are of the kind mesh.
    kind: Option<KindName>,
    /// The whole name: * is any text, also none, and ? is one character. Case counts.
    #[schemars(length(max = 256))]
    name: Option<String>,
    /// Members of this collection.
    collection: Option<String>,
    /// Direct children of this entity, or null for roots.
    #[serde(default, deserialize_with = "present")]
    parent: Option<Option<String>>,
    /// Entities with this material, or with none of their own and it in a slot of their mesh.
    material: Option<String>,
    /// Entities whose world bounds intersect this box. Touching counts.
    bounds: Option<Bounds>,
    /// What this refers to: entity/ID, collection/ID, door/ID, annotation/N or active_camera.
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

/// One entity with the fields that the call asked for.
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
    /// Its own material, or null.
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
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Found {
    /// The entities of this page, in the order of the bytes of their IDs.
    items: Vec<Item>,
    /// The number of all matches, also those of other pages.
    total: usize,
    /// The cursor of the next page, or null after the last one.
    next_cursor: Option<String>,
}

pub(super) fn query(cx: &mut QueryContext, input: Query) -> Result<Found> {
    let scene = cx.scene()?;
    let filters = input.filters.unwrap_or_default();
    check_filters(scene, &filters)?;
    let after = input
        .cursor
        .as_deref()
        .map(|cursor| after_cursor(cursor, scene.revision))
        .transpose()?;
    let fields = input.fields.unwrap_or_else(|| {
        let default = [Field::Name, Field::Kind, Field::Parent];
        default.into()
    });
    let asked = |field| fields.contains(&field);
    // Meshes are read only for what needs them.
    let evaluated = (filters.bounds.is_some() || asked(Field::WorldBounds))
        .then(|| cx.registry().evaluate(scene))
        .transpose()?;
    let bounds_of = |id: &str| -> Result<Option<Bounds>> {
        let found = evaluated.as_ref().map(|scene| scene.world_bounds(id));
        let found = found.transpose()?.flatten();
        Ok(found.map(|[min, max]| Bounds { min, max }))
    };

    let referred = filters
        .referenced_by
        .as_deref()
        .map(|referrer| referred(scene, referrer))
        .transpose()?;
    let pattern: Option<Vec<char>> = filters.name.as_deref().map(|name| name.chars().collect());
    let members = filters
        .collection
        .as_deref()
        .map(|id| &scene.collections[id].entities);
    let mut found: Vec<(&String, &Entity, Option<Bounds>)> = Vec::new();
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

    let total = found.len();
    let start = after.map_or(0, |after| {
        found.partition_point(|(id, _, _)| id.as_str() <= after)
    });
    let limit = input.limit.unwrap_or(DEFAULT_LIMIT);
    let page = &found[start..start + limit.min(total - start)];
    let next_cursor = page
        .last()
        .filter(|_| start + page.len() < total)
        .map(|(id, _, _)| format!("{}:{id}", scene.revision));

    let world = asked(Field::WorldMatrix)
        .then(|| world_matrices_validated(scene))
        .transpose()
        .map_err(scene_invalid)?;
    let mut referrers = asked(Field::ReferencedBy).then(|| references::of_entities(scene));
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
        items.push(Item {
            id: (*id).clone(),
            name: asked(Field::Name).then(|| entity.name.clone()),
            kind: asked(Field::Kind).then(|| KindName::of(&entity.content)),
            parent: asked(Field::Parent).then(|| entity.parent.clone()),
            collections: asked(Field::Collections).then(collections),
            referenced_by,
            material: asked(Field::Material).then(|| {
                material.map(|id| OwnMaterial {
                    id: id.clone(),
                    material: scene.materials[id].clone(),
                })
            }),
            transform: asked(Field::Transform).then(|| entity.transform.clone()),
            world_matrix: world.as_ref().map(|world| rows(world[*id])),
            world_bounds: asked(Field::WorldBounds)
                .then(|| match cached_bounds {
                    Some(bounds) => Ok(Some(*bounds)),
                    None => bounds_of(id),
                })
                .transpose()?,
        });
    }
    Ok(Found {
        items,
        total,
        next_cursor,
    })
}

/// Refuses a filter that is unknown or names something that is not there.
fn check_filters(scene: &Scene, filters: &Filters) -> Result<()> {
    if let Some(name) = filters.unknown.keys().next() {
        let message = format!("there is no filter {}", quoted(name));
        let path = pointer("/where", name);
        return Err(Error::new(Code::InputUnknownField, path, message).hint(FILTERS));
    }
    if let Some(id) = &filters.collection {
        require_collection(scene, "/where/collection", id)?;
    }
    if let Some(Some(id)) = &filters.parent {
        require_entity(scene, "/where/parent", id)?;
    }
    if let Some(id) = &filters.material {
        require_material(scene, "/where/material", id)?;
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

/// The entities that the referrer `text` refers to.
fn referred<'a>(scene: &'a Scene, text: &str) -> Result<BTreeSet<&'a str>> {
    const PATH: &str = "/where/referenced_by";
    let wanted = match text.split_once('/') {
        None if text == "active_camera" => Some(Referrer::ActiveCamera),
        Some(("entity", id)) if !id.is_empty() => {
            require_entity(scene, PATH, id)?;
            Some(Referrer::Entity(id))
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
        Some(("annotation", index)) => index
            .parse()
            .ok()
            .filter(|index| *index < scene.annotations.len())
            .map(Referrer::Annotation),
        _ => None,
    };
    let Some(wanted) = wanted else {
        let message = format!("{} names no referrer", quoted(text));
        return Err(invalid(PATH, message)
            .hint("use entity/ID, collection/ID, door/ID, annotation/N or active_camera"));
    };
    let mut found = BTreeSet::new();
    references::each(scene, |from, named, name| {
        if named == Named::Entity && from == wanted {
            found.insert(name.as_str());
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
