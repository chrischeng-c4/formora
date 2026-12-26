//! The steps for undo and redo. A step is a patch of the document in its own file, and an
//! index says which steps belong to one exact `project.json`.
//!
//! Both have the SHA-256 of something in their name, so a file never gets another content:
//! that of the step itself, and for an index that of its `project.json`. A crash and a reader
//! during a save therefore find an index with all its steps, for the old document or the new.
use super::disk;
use super::{AssetId, HistoryLimits};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use std::io;
use std::path::{Path, PathBuf};

const FOLDER: &str = "history";
/// More than an index with every permitted step needs.
const MAX_INDEX_BYTES: u64 = 16 * 1024 * 1024;
/// The limit of the whole history, so no step that is kept can be larger.
pub(super) const MAX_STEP_BYTES: u64 = 256 * 1024 * 1024;

/// Which steps can be undone and done again. The last one of each list is the next to go.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    pub(super) undo: Vec<Entry>,
    pub(super) redo: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    /// The SHA-256 of the file.
    step: String,
    bytes: u64,
}

/// What one edit did.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Step {
    /// The one that the edit made.
    pub revision: u64,
    pub operation: String,
    /// As in the answer of the edit.
    pub changes: Value,
    patch: Vec<Change>,
}

/// One value of the document: a field, or an entry of a field that is a collection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    pub(crate) field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) key: Option<Key>,
    /// Absent if the value was absent. Null is a value.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) before: Option<Value>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) after: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Key {
    Name(String),
    Index(usize),
}

fn present<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Undo,
    Redo,
}

// ---- patches ----

/// Equality that tells -0.0 from 0.0, because undo restores the exact document.
pub(crate) fn identical(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            x == y && x.as_f64().map(f64::to_bits) == y.as_f64().map(f64::to_bits)
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| identical(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| identical(a, b)))
        }
        _ => a == b,
    }
}

pub(crate) fn same(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => identical(a, b),
        (a, b) => a.is_none() && b.is_none(),
    }
}

/// Every name of two objects once, in one order.
fn names<'a>(a: &'a Map<String, Value>, b: &'a Map<String, Value>) -> Vec<&'a String> {
    let new = b.keys().filter(|name| !a.contains_key(*name));
    let mut names: Vec<_> = a.keys().chain(new).collect();
    names.sort_unstable();
    names
}

/// Compares two documents without `revision`. Each step finds what the one before it left,
/// so the entries that a list loses stand from its end.
pub(crate) fn between(before: &Value, after: &Value) -> Vec<Change> {
    let nothing = Map::new();
    let before = before.as_object().unwrap_or(&nothing);
    let after = after.as_object().unwrap_or(&nothing);
    let mut patch = Vec::new();
    for field in names(before, after) {
        if field == "revision" {
            continue;
        }
        let mut add = |key: Option<Key>, before: Option<&Value>, after: Option<&Value>| {
            if !same(before, after) {
                patch.push(Change {
                    field: field.clone(),
                    key,
                    before: before.cloned(),
                    after: after.cloned(),
                });
            }
        };
        match (before.get(field), after.get(field)) {
            (Some(Value::Object(old)), Some(Value::Object(new))) => {
                for name in names(old, new) {
                    let key = Key::Name(name.clone());
                    add(Some(key), old.get(name), new.get(name));
                }
            }
            (Some(Value::Array(old)), Some(Value::Array(new))) => {
                for index in (0..new.len()).chain((new.len()..old.len()).rev()) {
                    add(Some(Key::Index(index)), old.get(index), new.get(index));
                }
            }
            (old, new) => add(None, old, new),
        }
    }
    patch
}

/// Puts `to` in the place of `from`. `None` if something else is there.
fn exchange(
    document: &mut Value,
    change: &Change,
    from: Option<&Value>,
    to: Option<&Value>,
) -> Option<()> {
    let (values, name) = match &change.key {
        None => (document.as_object_mut()?, &change.field),
        Some(Key::Name(name)) => (document.get_mut(&change.field)?.as_object_mut()?, name),
        Some(Key::Index(index)) => {
            let list = document.get_mut(&change.field)?.as_array_mut()?;
            if !same(list.get(*index), from) {
                return None;
            }
            match (from, to) {
                (Some(_), Some(to)) => list[*index] = to.clone(),
                (None, Some(to)) if list.len() == *index => list.push(to.clone()),
                (Some(_), None) if list.len() == *index + 1 => list.truncate(*index),
                _ => return None,
            }
            return Some(());
        }
    };
    if !same(values.get(name), from) {
        return None;
    }
    match to {
        Some(to) => values.insert(name.clone(), to.clone()),
        None => values.remove(name),
    };
    Some(())
}

impl Step {
    pub fn from_patch(revision: u64, operation: &str, changes: Value, patch: Vec<Change>) -> Self {
        Self {
            revision,
            operation: operation.into(),
            changes,
            patch,
        }
    }

    pub fn new(
        revision: u64,
        operation: &str,
        changes: Value,
        before: &Value,
        after: &Value,
    ) -> Self {
        Self {
            revision,
            operation: operation.into(),
            changes,
            patch: between(before, after),
        }
    }

    /// Changes the document. `None` if the step does not fit it: then the document is useless.
    pub fn apply(&self, document: &mut Value, direction: Direction) -> Option<()> {
        match direction {
            Direction::Redo => self.patch.iter().try_for_each(|change| {
                exchange(
                    document,
                    change,
                    change.before.as_ref(),
                    change.after.as_ref(),
                )
            }),
            Direction::Undo => self.patch.iter().rev().try_for_each(|change| {
                exchange(
                    document,
                    change,
                    change.after.as_ref(),
                    change.before.as_ref(),
                )
            }),
        }
    }
}

// ---- files ----

fn step_name(hash: &str) -> String {
    format!("step-{hash}.json")
}

fn index_name(document: &AssetId) -> String {
    format!("index-{document}.json")
}

/// Whether Formora gives this name to a file of the history.
fn is_name(name: &str) -> bool {
    name.strip_prefix("step-")
        .or(name.strip_prefix("index-"))
        .and_then(|name| name.strip_suffix(".json"))
        .is_some_and(|hash| hash.parse::<AssetId>().is_ok())
}

fn json_bytes(value: &impl Serialize) -> Vec<u8> {
    // Neither texts, numbers nor JSON values can fail.
    serde_json::to_vec(value).expect("the history is JSON")
}

impl Entry {
    fn path(&self, project: &Path) -> PathBuf {
        project.join(FOLDER).join(step_name(&self.step))
    }

    /// `None` if the file is absent or damaged.
    pub fn read(&self, project: &Path) -> Option<Step> {
        let bytes = disk::read(&self.path(project), self.bytes).ok()?;
        if AssetId::of(&bytes).to_string() != self.step {
            return None;
        }
        serde_json::from_slice(&bytes).ok()
    }

    fn is_there(&self, project: &Path) -> bool {
        let found = self.path(project).metadata();
        found.is_ok_and(|found| found.is_file() && found.len() == self.bytes)
    }
}

/// Cuts a list before the nearest step that is not `usable`.
fn cut(list: &mut Vec<Entry>, usable: impl Fn(&Entry) -> bool) {
    let good = list.iter().rev().take_while(|step| usable(step));
    let good = good.count();
    list.drain(..list.len() - good);
}

impl History {
    /// The history that belongs to the document with this SHA-256. It ends at a step above
    /// the limit, because nothing later may allocate or add a size that nobody has checked.
    pub fn load(project: &Path, document: &AssetId) -> Option<Self> {
        let path = project.join(FOLDER).join(index_name(document));
        let bytes = disk::read(&path, MAX_INDEX_BYTES).ok()?;
        let mut history: Self = serde_json::from_slice(&bytes).ok()?;
        cut(&mut history.undo, |step| step.bytes <= MAX_STEP_BYTES);
        cut(&mut history.redo, |step| step.bytes <= MAX_STEP_BYTES);
        let mut steps = history.undo.iter().chain(&history.redo);
        steps
            .all(|entry| entry.step.parse::<AssetId>().is_ok())
            .then_some(history)
    }

    /// Without the steps behind a file that is absent. Tells whether there was one.
    pub fn check_files(&mut self, project: &Path) -> bool {
        let before = (self.undo.len(), self.redo.len());
        // The file has another size, or it is absent.
        cut(&mut self.undo, |step| step.is_there(project));
        cut(&mut self.redo, |step| step.is_there(project));
        before != (self.undo.len(), self.redo.len())
    }

    pub(crate) fn undo_steps(&self) -> usize {
        self.undo.len()
    }

    pub(crate) fn redo_steps(&self) -> usize {
        self.redo.len()
    }

    /// Adds the newest step and drops what is over the limits. Returns the content of the
    /// file of the step, if it stays.
    pub fn push(&mut self, step: &Step, limits: HistoryLimits) -> Option<Vec<u8>> {
        self.redo.clear();
        let bytes = json_bytes(step);
        self.undo.push(Entry {
            step: AssetId::of(&bytes).to_string(),
            bytes: bytes.len() as u64,
        });
        // An index is largest when all its steps are in one list, so that an undo after this
        // edit stays below the limit too.
        let size = |entry: &Entry| entry.bytes + json_bytes(entry).len() as u64 + 1;
        let mut total = json_bytes(&Self::default()).len() as u64;
        let fits = self
            .undo
            .iter()
            .rev()
            .take(limits.steps)
            .take_while(|entry| {
                total += size(entry);
                total <= limits.bytes
            });
        let fits = fits.count();
        self.undo.drain(..self.undo.len() - fits);
        (fits > 0).then_some(bytes)
    }

    /// Writes the step, if there is a new one, and the index for the document with this SHA-256.
    pub fn save(&self, project: &Path, document: &AssetId, step: Option<&[u8]>) -> io::Result<()> {
        if self.undo.is_empty() && self.redo.is_empty() {
            return Ok(());
        }
        let folder = disk::subfolder(project, FOLDER)?;
        if let Some(bytes) = step {
            let name = step_name(&AssetId::of(bytes).to_string());
            disk::replace(&folder.join(name), bytes)?;
        }
        disk::replace(&folder.join(index_name(document)), &json_bytes(self))?;
        disk::sync_folder(&folder)
    }

    /// Removes every other file of the history, and what a crash left.
    pub fn clean(&self, project: &Path, document: &AssetId) {
        let mut used: Vec<_> = self.undo.iter().chain(&self.redo).collect();
        used.sort_unstable_by(|a, b| a.step.cmp(&b.step));
        let index = index_name(document);
        disk::clean(&project.join(FOLDER), |name| {
            let finished = name.strip_suffix(disk::UNFINISHED).unwrap_or(name);
            let hash = name
                .strip_prefix("step-")
                .and_then(|name| name.strip_suffix(".json"));
            let is_used = hash.is_some_and(|hash| {
                used.binary_search_by(|entry| entry.step.as_str().cmp(hash))
                    .is_ok()
            });
            is_name(finished) && !is_used && name != index
        });
    }

    /// The bytes of all files.
    pub fn measure(project: &Path) -> io::Result<u64> {
        disk::measure(&project.join(FOLDER), is_name).map(|(_, bytes)| bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Undo and redo give both documents again, also after the step was in a file.
    #[track_caller]
    fn there_and_back(before: Value, after: Value, changes: usize) {
        let step = Step::new(1, "a.b", json!({}), &before, &after);
        let step: Step = serde_json::from_slice(&json_bytes(&step)).unwrap();
        assert_eq!(step.patch.len(), changes);
        let mut document = before.clone();
        step.apply(&mut document, Direction::Redo).unwrap();
        assert!(identical(&document, &after), "{document} is not {after}");
        step.apply(&mut document, Direction::Undo).unwrap();
        assert!(identical(&document, &before), "{document} is not {before}");
    }

    #[test]
    fn a_patch_restores_both_sides_exactly() {
        // null, an absent field and an empty collection are three things.
        there_and_back(json!({"a": null}), json!({}), 1);
        there_and_back(json!({"a": {}}), json!({"a": null}), 1);
        there_and_back(json!({"a": {}}), json!({}), 1);
        there_and_back(json!({"a": {"x": null}}), json!({"a": {}}), 1);
        there_and_back(
            json!({"a": 0.0, "b": [1]}),
            json!({"a": -0.0, "b": [1.0]}),
            2,
        );
        there_and_back(
            json!({"a": {"x": {"p": [0.0]}, "y": 1}}),
            json!({"a": {"x": {"p": [-0.0]}, "z": 1}}),
            3,
        );
        // Lists that grow, get shorter and change.
        there_and_back(json!({"a": [1, 2]}), json!({"a": [1, 3, 4, 5]}), 3);
        there_and_back(json!({"a": [1, 2, 3, 4]}), json!({"a": [2]}), 4);
        there_and_back(json!({"a": []}), json!({"a": {"0": 1}}), 1);
        there_and_back(json!({"revision": 1}), json!({"revision": 1}), 0);
        let revisions = Step::new(
            2,
            "a.b",
            json!({}),
            &json!({"revision": 1}),
            &json!({"revision": 2}),
        );
        assert!(revisions.patch.is_empty());
    }

    #[test]
    fn a_step_that_does_not_fit_is_refused() {
        let step = Step::new(
            1,
            "a.b",
            json!({}),
            &json!({"a": {"x": 1}, "l": [1], "n": 1}),
            &json!({"a": {"x": 2}, "l": [1, 2], "n": 2}),
        );
        for wrong in [
            json!({"a": {"x": 3}, "l": [1, 2], "n": 2}),
            json!({"a": {}, "l": [1, 2], "n": 2}),
            json!({"a": 1, "l": [1, 2], "n": 2}),
            json!({"a": {"x": 2}, "l": [1, 2, 3], "n": 2}),
            json!({"a": {"x": 2}, "l": [1], "n": 2}),
            json!({"a": {"x": 2}, "l": {}, "n": 2}),
            json!({"a": {"x": 2}, "l": [1, 2]}),
            json!([]),
        ] {
            let result = step.apply(&mut wrong.clone(), Direction::Undo);
            assert!(result.is_none(), "{wrong}");
        }
    }
}
