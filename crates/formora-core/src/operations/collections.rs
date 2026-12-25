//! `collection.*`. See `docs/scene.md#collections-and-instances`.
use super::structure::in_use;
use super::{Target, invalid, require_collection, require_entity, yes};
use crate::error::{Code, Error, quoted, shortened};
use crate::evaluated::MAX_INSTANCE_DEPTH;
use crate::instances::{self, Broken};
use crate::operation::{EditContext, Result};
use crate::references::{self, Named};
use crate::scene::{Collection, Scene, check_new_id};
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Create {
    /// The new ID: 1 to 128 of A-Z a-z 0-9 _ -
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// False hides the entities that the collection holds.
    #[serde(default = "yes")]
    visible: bool,
}

pub(super) fn create(cx: &mut EditContext, input: Create) -> Result<Target> {
    let Create { id, visible } = input;
    check_new_id("/id", &id)?;
    let collections = &mut cx.scene_mut().collections;
    if collections.contains_key(&id) {
        let message = format!("collection exists: {}", shortened(&id));
        return Err(Error::new(Code::CollectionExists, "/id", message));
    }
    let collection = Collection {
        entities: BTreeSet::new(),
        visible,
    };
    collections.insert(id.clone(), collection);
    Ok(Target { id })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Link {
    /// The collection.
    id: String,
    /// The entities to add.
    #[serde(default)]
    add: Vec<String>,
    /// The entities to take out. None of them may also be in add.
    #[serde(default)]
    remove: Vec<String>,
}

pub(super) fn link(cx: &mut EditContext, input: Link) -> Result<Target> {
    let Link { id, add, remove } = input;
    let scene = cx.scene_mut();
    require_collection(scene, "/id", &id)?;
    if add.is_empty() && remove.is_empty() {
        return Err(invalid("", "give at least one entity ID in add or remove"));
    }
    for (field, list) in [("add", &add), ("remove", &remove)] {
        for (i, entity) in list.iter().enumerate() {
            require_entity(scene, &format!("/{field}/{i}"), entity)?;
        }
    }
    let added: BTreeSet<&String> = add.iter().collect();
    if let Some(i) = remove.iter().position(|entity| added.contains(entity)) {
        let message = format!("{} is also in add", quoted(&remove[i]));
        return Err(invalid(&format!("/remove/{i}"), message));
    }
    let mut kept = scene.collections[&id].entities.clone();
    for entity in &remove {
        kept.remove(entity);
    }
    // The collection with the first `count` entities of `add`.
    let with = |scene: &mut Scene, count: usize| {
        if let Some(collection) = scene.collections.get_mut(&id) {
            collection.entities = kept.clone();
            collection.entities.extend(add[..count].iter().cloned());
        }
    };
    with(scene, add.len());
    if instances::broken(scene).is_some() {
        // A further member never repairs a cycle or a depth, so the first bad one is found
        // by halves.
        let (mut good, mut bad) = (0, add.len());
        while bad - good > 1 {
            let middle = good + (bad - good) / 2;
            with(scene, middle);
            if instances::broken(scene).is_some() {
                bad = middle;
            } else {
                good = middle;
            }
        }
        with(scene, bad);
        let path = format!("/add/{}", bad - 1);
        let entity = quoted(&add[bad - 1]);
        return Err(match instances::broken(scene) {
            Some(Broken::Deep(_)) => {
                let message = format!(
                    "with {entity} an instance would nest more than {MAX_INSTANCE_DEPTH} deep"
                );
                Error::new(Code::LimitExceeded, path, message)
            }
            _ => {
                let message = format!("with {entity} the collection would contain itself");
                Error::new(Code::SceneInstanceCycle, path, message)
            }
        });
    }
    Ok(Target { id })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SetVisible {
    /// The collection.
    id: String,
    /// False hides its entities. Copies of them in instances are still shown.
    visible: bool,
}

pub(super) fn set_visible(cx: &mut EditContext, input: SetVisible) -> Result<Target> {
    let SetVisible { id, visible } = input;
    let scene = cx.scene_mut();
    require_collection(scene, "/id", &id)?;
    if let Some(collection) = scene.collections.get_mut(&id) {
        collection.visible = visible;
    }
    Ok(Target { id })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Delete {
    /// The collection. No instance may show it. Its entities stay.
    id: String,
}

pub(super) fn delete(cx: &mut EditContext, input: Delete) -> Result<Target> {
    let id = input.id;
    let scene = cx.scene_mut();
    require_collection(scene, "/id", &id)?;
    let mut users = BTreeSet::new();
    references::each(scene, |from, named, name| {
        if named == Named::Collection && *name == id {
            users.insert(from.to_string());
        }
    });
    if !users.is_empty() {
        return Err(in_use("collection", &id, users));
    }
    scene.collections.remove(&id);
    Ok(Target { id })
}
