//! What the instances of a scene unfold to, known without unfolding them.
use crate::evaluated::MAX_INSTANCE_DEPTH;
use crate::scene::{EntityKind, Result, Scene, fail};
use std::collections::{BTreeMap, BTreeSet};

/// What one instance of a collection makes.
pub(crate) struct Unfolded {
    /// The instance levels below the collection: 0 if no member is an instance.
    pub depth: usize,
    /// The copies, at most `u64::MAX`.
    pub copies: u64,
}

/// The collection that the entity `id` instances.
pub(crate) fn instanced<'a>(scene: &'a Scene, id: &str) -> Option<&'a str> {
    match &scene.entities.get(id)?.content {
        EntityKind::Instance { collection } => Some(collection),
        _ => None,
    }
}

/// By collection ID. It takes a time in proportion to the members of all collections, not to the
/// copies. `Err` names a collection that holds itself through instances.
pub(crate) fn unfold(scene: &Scene) -> std::result::Result<BTreeMap<&str, Unfolded>, &str> {
    // The members of each collection whose collection is not yet known.
    let mut waiting: BTreeMap<&str, usize> = BTreeMap::new();
    let mut holders: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (id, collection) in &scene.collections {
        let mut count = 0;
        for member in &collection.entities {
            let below = instanced(scene, member).filter(|c| scene.collections.contains_key(*c));
            if let Some(below) = below {
                count += 1;
                holders.entry(below).or_default().push(id);
            }
        }
        waiting.insert(id, count);
    }
    let ready = waiting.iter().filter(|(_, count)| **count == 0);
    let mut ready: Vec<&str> = ready.map(|(id, _)| *id).collect();
    let mut done: BTreeMap<&str, Unfolded> = BTreeMap::new();
    while let Some(id) = ready.pop() {
        let mut unfolded = Unfolded {
            depth: 0,
            copies: 0,
        };
        for member in &scene.collections[id].entities {
            unfolded.copies = unfolded.copies.saturating_add(1);
            if let Some(below) = instanced(scene, member).and_then(|c| done.get(c)) {
                unfolded.depth = unfolded.depth.max(below.depth + 1);
                unfolded.copies = unfolded.copies.saturating_add(below.copies);
            }
        }
        done.insert(id, unfolded);
        for holder in holders.get(id).into_iter().flatten() {
            if let Some(count) = waiting.get_mut(holder) {
                *count -= 1;
                if *count == 0 {
                    ready.push(holder);
                }
            }
        }
    }
    // Every collection that is left waits for one that is left, so the walk ends on a cycle.
    let mut left = scene.collections.keys().map(String::as_str);
    let Some(mut id) = left.find(|id| !done.contains_key(id)) else {
        return Ok(done);
    };
    let mut seen = BTreeSet::new();
    while seen.insert(id) {
        let mut below = scene.collections[id]
            .entities
            .iter()
            .filter_map(|member| instanced(scene, member));
        match below.find(|c| scene.collections.contains_key(*c) && !done.contains_key(c)) {
            Some(next) => id = next,
            None => break,
        }
    }
    Err(id)
}

/// A rule that the instances of a scene break.
pub(crate) enum Broken<'a> {
    /// A collection on a cycle.
    Cycle(&'a str),
    /// An instance that nests too deep.
    Deep(&'a str),
}

/// A collection must not hold itself, and instances must not nest too deep.
pub(crate) fn broken(scene: &Scene) -> Option<Broken<'_>> {
    // Without a collection there is no instance: its reference would name nothing.
    if scene.collections.is_empty() {
        return None;
    }
    let unfolded = match unfold(scene) {
        Ok(unfolded) => unfolded,
        Err(id) => return Some(Broken::Cycle(id)),
    };
    let mut ids = scene.entities.keys().map(String::as_str);
    ids.find(|id| {
        instanced(scene, id)
            .and_then(|c| unfolded.get(c))
            .is_some_and(|below| below.depth >= MAX_INSTANCE_DEPTH)
    })
    .map(Broken::Deep)
}

pub(crate) fn check(scene: &Scene) -> Result<()> {
    match broken(scene) {
        None => Ok(()),
        Some(Broken::Cycle(id)) => fail(format!("collection {id} holds itself through instances")),
        Some(Broken::Deep(id)) => fail(format!(
            "the instance {id} nests more than {MAX_INSTANCE_DEPTH} deep"
        )),
    }
}
