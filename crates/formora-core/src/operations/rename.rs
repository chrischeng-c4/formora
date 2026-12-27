//! `scene.rename` and `scene.rename_many`. See `docs/scene.md`.
use super::query::{Filters, KindOf, matching_ids};
use super::{invalid, require_collection, require_entity, require_material};
use crate::anim;
use crate::error::{Code, Error, did_you_mean, quoted, shortened};
use crate::operation::{EditContext, Result};
use crate::references::{self, Named};
use crate::scene::{Scene, check_new_id, object_states, unknown_mesh, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The most matched items that `scene.rename_many` can rename in one call.
const MAX_RENAME_ITEMS: usize = 1000;

fn exists_error(of: KindOf, path: &str, message: impl Into<String>) -> Error {
    let code = match of {
        KindOf::Entities => Code::EntityExists,
        KindOf::Meshes => Code::MeshExists,
        KindOf::Materials => Code::MaterialExists,
        KindOf::Collections => Code::CollectionExists,
    };
    Error::new(code, path, message)
}

fn require_item(scene: &Scene, of: KindOf, path: &str, id: &str) -> Result<()> {
    match of {
        KindOf::Entities => require_entity(scene, path, id),
        KindOf::Meshes => {
            if scene.mesh_assets.contains_key(id) {
                Ok(())
            } else {
                let hint = did_you_mean(id, scene.mesh_assets.keys().map(String::as_str));
                Err(unknown_mesh(path, id).hint(hint))
            }
        }
        KindOf::Materials => require_material(scene, path, id),
        KindOf::Collections => require_collection(scene, path, id),
    }
}

fn contains_id(scene: &Scene, of: KindOf, id: &str) -> bool {
    match of {
        KindOf::Entities => scene.entities.contains_key(id),
        KindOf::Meshes => scene.mesh_assets.contains_key(id),
        KindOf::Materials => scene.materials.contains_key(id),
        KindOf::Collections => scene.collections.contains_key(id),
    }
}

fn singular(of: KindOf) -> &'static str {
    match of {
        KindOf::Entities => "entity",
        KindOf::Meshes => "mesh",
        KindOf::Materials => "material",
        KindOf::Collections => "collection",
    }
}

/// Moves map entries in `map` according to `renames` (`old_id -> new_id`), safely handling
/// chains (`a -> b, b -> c`) and cycles (`a -> b, b -> a`).
fn move_keys<V>(map: &mut BTreeMap<String, V>, renames: &BTreeMap<String, String>) {
    let mut moved = Vec::with_capacity(renames.len());
    for old_id in renames.keys() {
        if let Some(value) = map.remove(old_id) {
            moved.push((renames[old_id].clone(), value));
        }
    }
    for (new_id, value) in moved {
        map.insert(new_id, value);
    }
}

/// Applies validated simultaneous ID renames (`old_id -> new_id`) and updates all references
/// across the scene in one atomic step.
fn apply_id_renames(
    scene: &mut Scene,
    of: KindOf,
    renames: &BTreeMap<String, String>,
) -> Result<()> {
    if renames.is_empty() {
        return Ok(());
    }
    match of {
        KindOf::Entities => {
            move_keys(&mut scene.entities, renames);
            move_keys(&mut scene.physics_bodies, renames);
            move_keys(&mut scene.physics_colliders, renames);
            move_keys(&mut scene.characters, renames);
            move_keys(&mut scene.modifiers, renames);
            move_keys(&mut scene.procedural_bindings, renames);
            move_keys(&mut scene.camera_lens, renames);
            move_keys(&mut scene.cloth, renames);
            move_keys(&mut scene.softbodies, renames);
            move_keys(&mut scene.geometry_caches, renames);
            move_keys(&mut scene.game.components, renames);
            references::each_mut(scene, |_, named, reference| {
                if named == Named::Entity {
                    if let Some(new_id) = renames.get(reference.as_str()) {
                        reference.clone_from(new_id);
                    }
                }
            });
            if let Some(states) = object_states(&mut scene.object_context) {
                let mut moved = Vec::new();
                for old_id in renames.keys() {
                    if let Some(state) = states.remove(old_id) {
                        moved.push((renames[old_id].clone(), state));
                    }
                }
                // State left over under any new ID would move the entity.
                for new_id in renames.values() {
                    states.remove(new_id);
                }
                for (new_id, state) in moved {
                    states.insert(new_id, state);
                }
            }
            move_keys(&mut scene.lightmaps, renames);
            anim::rename_entity_targets(scene, renames);
            crate::constraints::rename_entity_targets(scene, renames);
            crate::modifier::rename_entity_targets(scene, renames);
            crate::asset_lib::rename_ids(scene, crate::asset_lib::AssetKind::Entity, renames);
            crate::particles::rename_entity_targets(scene, renames);
            crate::fracture::rename_entity_targets(scene, renames);
            crate::sequence::rename_entity_targets(scene, renames);
        }
        KindOf::Meshes => {
            move_keys(&mut scene.mesh_assets, renames);
            move_keys(&mut scene.mesh_selections, renames);
            move_keys(&mut scene.shape_keys, renames);
            move_keys(&mut scene.multires, renames);
            move_keys(&mut scene.skin_bindings, renames);
            move_keys(&mut scene.lod_assets, renames);
            crate::geom_cache::rename_mesh_refs(scene, renames);
            references::each_mut(scene, |_, named, reference| {
                if named == Named::Mesh {
                    if let Some(new_id) = renames.get(reference.as_str()) {
                        reference.clone_from(new_id);
                    }
                }
            });
            anim::rename_mesh_targets(scene, renames);
            crate::asset_lib::rename_ids(scene, crate::asset_lib::AssetKind::Mesh, renames);
            crate::particles::rename_mesh_targets(scene, renames);
            crate::fracture::rename_mesh_targets(scene, renames);
        }
        KindOf::Materials => {
            move_keys(&mut scene.materials, renames);
            move_keys(&mut scene.material_graphs, renames);
            crate::material_graph::rename_material_references(scene, renames);
            references::each_mut(scene, |_, named, reference| {
                if named == Named::Material {
                    if let Some(new_id) = renames.get(reference.as_str()) {
                        reference.clone_from(new_id);
                    }
                }
            });
            for handle in scene.mesh_assets.values_mut() {
                let touches = handle
                    .get()?
                    .material_slots
                    .iter()
                    .flatten()
                    .any(|slot| renames.contains_key(slot.as_str()));
                if touches {
                    for slot in handle.make_mut()?.material_slots.iter_mut().flatten() {
                        if let Some(new_id) = renames.get(slot.as_str()) {
                            slot.clone_from(new_id);
                        }
                    }
                }
            }
            anim::rename_material_targets(scene, renames);
            crate::asset_lib::rename_ids(scene, crate::asset_lib::AssetKind::Material, renames);
            crate::fracture::rename_material_targets(scene, renames);
        }
        KindOf::Collections => {
            move_keys(&mut scene.collections, renames);
            references::each_mut(scene, |_, named, reference| {
                if named == Named::Collection {
                    if let Some(new_id) = renames.get(reference.as_str()) {
                        reference.clone_from(new_id);
                    }
                }
            });
            crate::asset_lib::rename_ids(scene, crate::asset_lib::AssetKind::Collection, renames);
        }
    }
    Ok(())
}

// ---- scene.rename ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Rename {
    /// What to rename: entities (default), meshes, materials or collections.
    #[serde(default)]
    of: KindOf,
    /// The item to rename.
    id: String,
    /// Its new ID: 1 to 128 of A-Z a-z 0-9 _ -. Every reference follows it.
    #[schemars(length(min = 1, max = 128))]
    new_id: Option<String>,
    /// Its new display name. Only for entities.
    name: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Renamed {
    /// The ID that the item has now.
    id: String,
}

pub(super) fn rename(cx: &mut EditContext, input: Rename) -> Result<Renamed> {
    let Rename {
        of,
        id,
        new_id,
        name,
    } = input;
    if of != KindOf::Entities {
        if name.is_some() {
            let message = format!("{} have no display name; use new_id", of.as_str());
            return Err(invalid("/name", message));
        }
        if new_id.is_none() {
            return Err(invalid("/new_id", "give new_id"));
        }
    } else if new_id.is_none() && name.is_none() {
        return Err(invalid("", "give new_id, name or both"));
    }

    let scene = cx.scene_mut();
    require_item(scene, of, "/id", &id)?;
    let new_id = new_id.unwrap_or_else(|| id.clone());
    check_new_id("/new_id", &new_id)?;
    if new_id != id && contains_id(scene, of, &new_id) {
        let message = format!("{} exists: {}", singular(of), shortened(&new_id));
        return Err(exists_error(of, "/new_id", message));
    }
    if let Some(name) = name {
        if let Some(entity) = scene.entities.get_mut(&id) {
            entity.name = name;
        }
    }
    if new_id != id {
        let renames = BTreeMap::from([(id, new_id.clone())]);
        apply_id_renames(scene, of, &renames)?;
    }
    Ok(Renamed { id: new_id })
}

// ---- scene.rename_many ----

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum RenameField {
    /// The display name of an entity. Only for entities.
    Name,
    /// The ID. Every reference follows it.
    Id,
}

fn one_u64() -> u64 {
    1
}

fn one_usize() -> usize {
    1
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Numbering {
    /// First number in the sequence. The default is 1.
    #[serde(default = "one_u64")]
    start: u64,
    /// Minimum digit width, padded with leading zeros. The default is 1.
    #[schemars(range(min = 1, max = 20))]
    #[serde(default = "one_usize")]
    digits: usize,
    /// Text placed between the base value and the number. The default is empty.
    #[serde(default)]
    separator: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RenameMany {
    /// What to rename: entities (default), meshes, materials or collections.
    #[serde(default)]
    of: KindOf,
    /// Filters selecting items to rename, using the same rules as scene.query.
    #[serde(rename = "where")]
    filters: Option<Filters>,
    /// Which field to rename: name (entities only) or id.
    field: RenameField,
    /// Case-sensitive literal text to replace everywhere it occurs. Must be non-empty.
    find: Option<String>,
    /// Replacement text for find. Required when find is given.
    replace: Option<String>,
    /// Text prepended to the value.
    prefix: Option<String>,
    /// Text appended to the value.
    suffix: Option<String>,
    /// Sequential number appended in sorted original-ID order.
    number: Option<Numbering>,
}

#[derive(Serialize, JsonSchema)]
struct RenamedItem {
    /// The item's ID after the rename.
    id: String,
    /// The value before the rename.
    old: String,
    /// The value after the rename.
    new: String,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct RenamedMany {
    /// Every item whose value changed, in sorted original-ID order.
    items: Vec<RenamedItem>,
    /// Number of changed items.
    count: usize,
}

pub(super) fn rename_many(cx: &mut EditContext, input: RenameMany) -> Result<RenamedMany> {
    let RenameMany {
        of,
        filters,
        field,
        find,
        replace,
        prefix,
        suffix,
        number,
    } = input;

    if of != KindOf::Entities && field == RenameField::Name {
        let message = format!("{} have no display name; use field \"id\"", of.as_str());
        return Err(invalid("/field", message));
    }
    if find.is_none()
        && replace.is_none()
        && prefix.is_none()
        && suffix.is_none()
        && number.is_none()
    {
        return Err(invalid(
            "",
            "give at least one of find, prefix, suffix or number",
        ));
    }
    match (&find, &replace) {
        (Some(f), _) if f.is_empty() => {
            return Err(invalid("/find", "find must not be empty"));
        }
        (Some(_), None) => {
            return Err(invalid("/replace", "give replace together with find"));
        }
        (None, Some(_)) => {
            return Err(invalid("/replace", "replace requires find"));
        }
        _ => {}
    }

    let filters = filters.unwrap_or_default();
    let matched = matching_ids(cx.scene(), cx.registry(), of, &filters)?;
    if matched.len() > MAX_RENAME_ITEMS {
        let message = format!(
            "matched {} items, at most {MAX_RENAME_ITEMS} can be renamed at once",
            matched.len()
        );
        return Err(
            Error::new(Code::LimitExceeded, "/where", message).hint("narrow the where filter")
        );
    }

    let transform = |current: &str, index: usize| -> Result<String> {
        let mut value = match (&find, &replace) {
            (Some(f), Some(r)) => current.replace(f.as_str(), r.as_str()),
            _ => current.to_owned(),
        };
        if let Some(p) = &prefix {
            value = format!("{p}{value}");
        }
        if let Some(s) = &suffix {
            value.push_str(s);
        }
        if let Some(num) = &number {
            let n = num
                .start
                .checked_add(index as u64)
                .ok_or_else(|| invalid("/number/start", "numbering overflowed u64"))?;
            let width = num.digits;
            value.push_str(&format!("{}{n:0width$}", num.separator));
        }
        Ok(value)
    };

    let scene = cx.scene_mut();
    match field {
        RenameField::Name => {
            let mut items = Vec::new();
            for (index, id) in matched.into_iter().enumerate() {
                let old = scene.entities[&id].name.clone();
                let new = transform(&old, index)?;
                if new != old {
                    if let Some(entity) = scene.entities.get_mut(&id) {
                        entity.name.clone_from(&new);
                    }
                    items.push(RenamedItem { id, old, new });
                }
            }
            let count = items.len();
            Ok(RenamedMany { items, count })
        }
        RenameField::Id => {
            let matched_set: BTreeSet<&str> = matched.iter().map(String::as_str).collect();
            let mut planned: Vec<(String, String)> = Vec::with_capacity(matched.len());
            let mut targets: BTreeMap<String, String> = BTreeMap::new();
            for (index, old_id) in matched.iter().enumerate() {
                let new_id = transform(old_id, index)?;
                if !valid_id(&new_id) {
                    let message = format!(
                        "{} would become {}, which is not a valid ID",
                        quoted(old_id),
                        quoted(&new_id)
                    );
                    return Err(invalid("", message).hint("use 1 to 128 of A-Z a-z 0-9 _ -"));
                }
                if let Some(other) = targets.insert(new_id.clone(), old_id.clone()) {
                    let message = format!(
                        "duplicate target ID {}: both {} and {} would become {}",
                        quoted(&new_id),
                        quoted(&other),
                        quoted(old_id),
                        quoted(&new_id)
                    );
                    return Err(exists_error(of, "", message));
                }
                if new_id != *old_id
                    && contains_id(scene, of, &new_id)
                    && !matched_set.contains(new_id.as_str())
                {
                    let message = format!(
                        "{} {} already exists (renaming {})",
                        singular(of),
                        quoted(&new_id),
                        quoted(old_id)
                    );
                    return Err(exists_error(of, "", message));
                }
                planned.push((old_id.clone(), new_id));
            }

            let mut renames = BTreeMap::new();
            let mut items = Vec::new();
            for (old_id, new_id) in planned {
                if old_id != new_id {
                    renames.insert(old_id.clone(), new_id.clone());
                    items.push(RenamedItem {
                        id: new_id.clone(),
                        old: old_id,
                        new: new_id,
                    });
                }
            }
            apply_id_renames(scene, of, &renames)?;
            let count = items.len();
            Ok(RenamedMany { items, count })
        }
    }
}
