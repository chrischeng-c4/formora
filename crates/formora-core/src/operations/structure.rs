//! `scene.rename`, `scene.reparent`, `scene.duplicate` and `scene.delete`. See `docs/scene.md`.
use super::{Target, invalid, require_entity, yes};
use crate::error::{Code, Error, quoted, shortened};
use crate::operation::{EditContext, Result, scene_invalid};
use crate::references::{self, Named, Referrer};
use crate::scene::{
    EntityKind, Geometry, Scene, Transform, check_new_id, forget_placement, object_states,
    remove_entity, unknown_entity,
};
use crate::transforms::{
    Delta, TransformRotation, decompose, local_matrix, world_matrices_validated,
};
use glam::{DMat4, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

fn entity_exists(path: &str, id: &str) -> Error {
    let message = format!("entity exists: {}", shortened(id));
    Error::new(Code::EntityExists, path, message)
}

/// `scene.in_use` with `details.referenced_by`. `what` names the thing that is used.
pub(super) fn in_use(what: &str, id: &str, referrers: BTreeSet<String>) -> Error {
    let mut message = format!("the {what} {} is used", quoted(id));
    if let Some(first) = referrers.first() {
        message = format!("{message} by {}", shortened(first));
    }
    if referrers.len() > 1 {
        message = format!("{message} and {} more", referrers.len() - 1);
    }
    let details = Map::from_iter([("referenced_by".into(), referrers.into_iter().collect())]);
    Error::new(Code::SceneInUse, "/id", message)
        .hint("first delete or change what details.referenced_by lists")
        .details(details)
}

/// `id` and all its descendants.
fn subtree<'a>(scene: &'a Scene, id: &'a str) -> BTreeSet<&'a str> {
    let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (child, entity) in &scene.entities {
        if let Some(parent) = &entity.parent {
            children.entry(parent).or_default().push(child);
        }
    }
    let mut found = BTreeSet::new();
    let mut open = vec![id];
    while let Some(id) = open.pop() {
        found.insert(id);
        open.extend(children.get(id).into_iter().flatten());
    }
    found
}

// ---- rename ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Rename {
    /// The entity.
    id: String,
    /// Its new ID: 1 to 128 of A-Z a-z 0-9 _ -. Every reference follows it.
    #[schemars(length(min = 1, max = 128))]
    new_id: Option<String>,
    /// Its new name, a text for people.
    name: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Renamed {
    /// The ID that the entity has now.
    id: String,
}

pub(super) fn rename(cx: &mut EditContext, input: Rename) -> Result<Renamed> {
    let Rename { id, new_id, name } = input;
    if new_id.is_none() && name.is_none() {
        return Err(invalid("", "give new_id, name or both"));
    }
    let scene = cx.scene_mut();
    require_entity(scene, "/id", &id)?;
    let new_id = new_id.unwrap_or_else(|| id.clone());
    check_new_id("/new_id", &new_id)?;
    if new_id != id && scene.entities.contains_key(&new_id) {
        return Err(entity_exists("/new_id", &new_id));
    }
    let Some(mut entity) = scene.entities.remove(&id) else {
        return Err(unknown_entity(scene, "/id", &id));
    };
    if let Some(name) = name {
        entity.name = name;
    }
    scene.entities.insert(new_id.clone(), entity);
    if new_id != id {
        references::each_mut(scene, |_, named, reference| {
            if named == Named::Entity && *reference == id {
                reference.clone_from(&new_id);
            }
        });
        if let Some(states) = object_states(&mut scene.object_context) {
            // State that was left over under the new ID would move the entity.
            states.remove(&new_id);
            if let Some(state) = states.remove(&id) {
                states.insert(new_id.clone(), state);
            }
        }
    }
    Ok(Renamed { id: new_id })
}

// ---- reparent ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Reparent {
    /// The entity. Its descendants move with it.
    id: String,
    /// The new parent. Without it the entity becomes a root.
    parent: Option<String>,
    /// True keeps the world placement; false keeps the stored transform, so the entity moves.
    #[serde(default = "yes")]
    keep_world: bool,
}

pub(super) fn reparent(cx: &mut EditContext, input: Reparent) -> Result<Target> {
    let Reparent {
        id,
        parent,
        keep_world,
    } = input;
    let scene = cx.scene_mut();
    require_entity(scene, "/id", &id)?;
    if let Some(parent) = &parent {
        require_entity(scene, "/parent", parent)?;
        let mut above = Some(parent);
        while let Some(current) = above {
            if *current == id {
                let message = format!("{} is the entity or below it", quoted(parent));
                return Err(Error::new(Code::SceneParentCycle, "/parent", message));
            }
            above = scene.entities[current].parent.as_ref();
        }
    }
    // The present parent changes nothing, not even the stored form of the transform.
    if scene.entities[&id].parent == parent {
        return Ok(Target { id });
    }
    let placed = keep_world
        .then(|| keeping_world(scene, &id, parent.as_deref()))
        .transpose()?;
    if let Some(entity) = scene.entities.get_mut(&id) {
        entity.parent = parent;
        if let Some(transform) = placed {
            entity.transform = transform;
        }
    }
    forget_parent_inverse(scene, &id);
    Ok(Target { id })
}

/// The inverse belongs to the parent that the entity had.
fn forget_parent_inverse(scene: &mut Scene, id: &str) {
    let Some(states) = object_states(&mut scene.object_context) else {
        return;
    };
    let state = states.get_mut(id).and_then(Value::as_object_mut);
    if state.is_some_and(|s| s.remove("parent_inverse").is_some() && s.is_empty()) {
        forget_placement(&mut scene.object_context, id);
    }
}

/// The transform that keeps the world matrix of `id` below `parent`, without `parent_inverse`.
fn keeping_world(scene: &Scene, id: &str, parent: Option<&str>) -> Result<Transform> {
    let world = world_matrices_validated(scene).map_err(scene_invalid)?;
    let old = world[id];
    let above = parent.map_or(DMat4::IDENTITY, |parent| world[parent]);
    let present = &scene.entities[id].transform;
    let like = DVec3::from_array(present.scale) * DVec3::from_array(present.delta.scale);
    // A parent with a scale of 0 has no inverse, and the result is then not finite.
    let (translation, rotation, scale) = decompose(above.inverse() * old, like);
    let transform = Transform {
        translation: translation.to_array(),
        rotation: TransformRotation::Quaternion(rotation.to_array()),
        scale: scale.to_array(),
        precision: present.precision,
        delta: Delta::default(),
    };
    // The same product as the scene makes from now on.
    let kept = local_matrix(&transform).is_ok_and(|local| same_placement(old, above * local));
    if !kept {
        let message = format!(
            "no translation, rotation and scale keep the world placement of {}",
            quoted(id)
        );
        return Err(
            Error::new(Code::SceneUnrepresentableTransform, "/parent", message).hint(
                "set keep_world to false, or choose a parent with the same scale on all axes",
            ),
        );
    }
    if let Some((door, _)) = scene
        .doors
        .iter()
        .find(|(_, door)| door.entity == id && !door.agrees_with(&transform))
    {
        let message = format!(
            "door/{} sets the rotation of {}, and another one would be needed",
            shortened(door),
            quoted(id)
        );
        return Err(
            Error::new(Code::SceneInUse, "/parent", message).hint("set keep_world to false")
        );
    }
    Ok(transform)
}

/// The tolerance of `docs/scene.md`: for the 3 x 3 part and the translation each, 1e-9 times
/// the largest of 1 and the values of that part.
fn same_placement(old: DMat4, new: DMat4) -> bool {
    const TOLERANCE: f64 = 1e-9;
    let turns = |m: DMat4| [m.x_axis, m.y_axis, m.z_axis].map(|c| c.truncate());
    let largest = |v: DVec3| v.abs().max_element();
    let scale = turns(old).map(largest).into_iter().fold(1.0, f64::max);
    let position = old.w_axis.truncate();
    new.is_finite()
        && turns(old)
            .into_iter()
            .zip(turns(new))
            .all(|(old, new)| largest(old - new) <= TOLERANCE * scale)
        && largest(position - new.w_axis.truncate()) <= TOLERANCE * largest(position).max(1.0)
}

// ---- duplicate ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Duplicate {
    /// The entity. Its descendants are copied with it.
    id: String,
    /// The ID of the copy. The copy of a descendant gets NEWID_OLDID.
    #[schemars(length(min = 1, max = 128))]
    new_id: String,
    /// True uses the same meshes and materials; false copies them too, as NEWID_ID.
    #[serde(default)]
    linked: bool,
    /// Metres to add to the translation of the copy.
    #[serde(default)]
    offset: [f64; 3],
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Duplicated {
    /// The ID of the copy.
    id: String,
    /// The ID of each copied entity with that of its copy.
    entities: BTreeMap<String, String>,
}

/// The meshes and materials of an unlinked duplicate: the ID of each with that of its copy.
struct Data {
    meshes: BTreeMap<String, String>,
    materials: BTreeMap<String, String>,
}

impl Data {
    /// What the entities `ids` use, with the material slots of their meshes.
    fn of(scene: &Scene, ids: &BTreeMap<String, String>, new_id: &str) -> Result<Self> {
        let mut meshes = BTreeSet::new();
        let mut materials = BTreeSet::new();
        for id in ids.keys() {
            if let EntityKind::Mesh { geometry, material } = &scene.entities[id].content {
                materials.extend(material.as_ref());
                if let Geometry::Asset { id } = geometry {
                    meshes.insert(id);
                }
            }
        }
        for mesh in &meshes {
            materials.extend(scene.mesh(mesh)?.material_slots.iter().flatten());
        }
        let copies = |ids: BTreeSet<&String>, taken: &dyn Fn(&str) -> bool, what: &str| {
            let copy = |id: &String| {
                let new = format!("{new_id}_{id}");
                check_new_id("/new_id", &new)?;
                if taken(&new) {
                    let message = format!("the {what} {} exists", quoted(&new));
                    return Err(invalid("/new_id", message));
                }
                Ok((id.clone(), new))
            };
            ids.into_iter()
                .map(copy)
                .collect::<Result<BTreeMap<_, _>>>()
        };
        Ok(Self {
            meshes: copies(meshes, &|id| scene.mesh_assets.contains_key(id), "mesh")?,
            materials: copies(
                materials,
                &|id| scene.materials.contains_key(id),
                "material",
            )?,
        })
    }

    /// Makes the copies. A mesh without slot materials keeps its content, so it needs no
    /// new file.
    fn add(&self, scene: &mut Scene) -> Result<()> {
        for (old, new) in &self.materials {
            if let Some(material) = scene.materials.get(old).cloned() {
                scene.materials.insert(new.clone(), material);
            }
        }
        for (old, new) in &self.meshes {
            let slots = scene.mesh(old)?.material_slots.iter().flatten().count();
            let Some(mut mesh) = scene.mesh_assets.get(old).cloned() else {
                continue;
            };
            if slots > 0 {
                for slot in mesh.make_mut()?.material_slots.iter_mut().flatten() {
                    if let Some(new) = self.materials.get(slot) {
                        slot.clone_from(new);
                    }
                }
            }
            scene.mesh_assets.insert(new.clone(), mesh);
        }
        Ok(())
    }

    /// Makes the content of a copy use the copied data.
    fn rename(&self, content: &mut EntityKind) {
        if let EntityKind::Mesh { geometry, material } = content {
            if let Some(material) = material {
                material.clone_from(&self.materials[material]);
            }
            if let Geometry::Asset { id } = geometry {
                id.clone_from(&self.meshes[id]);
            }
        }
    }
}

pub(super) fn duplicate(cx: &mut EditContext, input: Duplicate) -> Result<Duplicated> {
    let Duplicate {
        id,
        new_id,
        linked,
        offset,
    } = input;
    let scene = cx.scene_mut();
    require_entity(scene, "/id", &id)?;
    let copy_of = |old: &str| {
        if old == id {
            new_id.clone()
        } else {
            format!("{new_id}_{old}")
        }
    };
    let subtree = subtree(scene, &id).into_iter();
    let ids: BTreeMap<String, String> = subtree.map(|old| (old.to_owned(), copy_of(old))).collect();
    // The root first: a bad `new_id` would also make every other one bad.
    check_new_id("/new_id", &new_id)?;
    for new in ids.values() {
        check_new_id("/new_id", new)?;
        if scene.entities.contains_key(new) {
            return Err(entity_exists("/new_id", new));
        }
    }
    let data = (!linked)
        .then(|| Data::of(scene, &ids, &new_id))
        .transpose()?;
    if let Some(data) = &data {
        data.add(scene)?;
    }
    for (old, new) in &ids {
        let mut entity = scene.entities[old].clone();
        if *old == id {
            let translation = &mut entity.transform.translation;
            *translation = std::array::from_fn(|axis| translation[axis] + offset[axis]);
        } else {
            entity.parent = entity.parent.map(|parent| ids[&parent].clone());
        }
        if let Some(data) = &data {
            data.rename(&mut entity.content);
        }
        scene.entities.insert(new.clone(), entity);
    }
    for collection in scene.collections.values_mut() {
        let members = collection.entities.iter();
        let copies: Vec<_> = members.filter_map(|id| ids.get(id).cloned()).collect();
        collection.entities.extend(copies);
    }
    if let Some(states) = object_states(&mut scene.object_context) {
        for (old, new) in &ids {
            // State that was left over under the new ID would move the copy.
            states.remove(new);
            if let Some(state) = states.get(old).cloned() {
                states.insert(new.clone(), state);
            }
        }
    }
    Ok(Duplicated {
        id: new_id,
        entities: ids,
    })
}

// ---- delete ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Delete {
    /// The entity. No door, note or active camera may refer to what is deleted.
    id: String,
    /// True also deletes its descendants. Without it an entity with children stays.
    #[serde(default)]
    recursive: bool,
}

pub(super) fn delete(cx: &mut EditContext, input: Delete) -> Result<Target> {
    let Delete { id, recursive } = input;
    let scene = cx.scene_mut();
    require_entity(scene, "/id", &id)?;
    let gone = subtree(scene, &id);
    if !recursive && gone.len() > 1 {
        let children: Vec<_> = scene
            .entities
            .iter()
            .filter(|(_, entity)| entity.parent.as_ref() == Some(&id))
            .map(|(child, _)| child.clone())
            .collect();
        let message = format!("the entity {} has children", quoted(&id));
        let details = Map::from_iter([("children".into(), children.into())]);
        return Err(Error::new(Code::SceneHasChildren, "/id", message)
            .hint("set recursive to delete them too")
            .details(details));
    }
    // A collection lets an entity go, and what is deleted goes together. All else blocks.
    let mut users = BTreeSet::new();
    references::each(scene, |from, named, name| {
        let goes = match from {
            Referrer::Collection(_) => true,
            Referrer::Entity(from) => gone.contains(from),
            _ => false,
        };
        if named == Named::Entity && !goes && gone.contains(name.as_str()) {
            users.insert(from.to_string());
        }
    });
    if !users.is_empty() {
        return Err(in_use("entity", &id, users));
    }
    let gone: Vec<String> = gone.into_iter().map(str::to_owned).collect();
    for id in &gone {
        remove_entity(scene, id);
    }
    Ok(Target { id })
}
