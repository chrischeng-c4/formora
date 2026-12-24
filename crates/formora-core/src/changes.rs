//! What differs between two states of a document. See `docs/operations.md`.
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// Compares two documents field by field without knowing their names, so that a collection
/// that the format gets later is reported too.
pub fn between(before: &Value, after: &Value) -> Value {
    let names: BTreeSet<&String> = [before, after]
        .into_iter()
        .filter_map(Value::as_object)
        .flat_map(Map::keys)
        // Each answer states the revision by itself.
        .filter(|name| *name != "revision")
        .collect();
    let mut changes = Map::new();
    let mut fields = Vec::new();
    for name in names {
        // An absent field, null and an empty collection are the same.
        let value = |document: &'_ Value| document.get(name).cloned().unwrap_or(Value::Null);
        let (old, new) = (value(before), value(after));
        let difference = match (&old, &new) {
            (Value::Null, Value::Null) => continue,
            (Value::Object(_) | Value::Null, Value::Object(_) | Value::Null) => by_key(&old, &new),
            (Value::Array(_) | Value::Null, Value::Array(_) | Value::Null) => by_index(&old, &new),
            _ => {
                if old != new {
                    fields.push(name);
                }
                continue;
            }
        };
        if let Some(difference) = difference {
            changes.insert(name.clone(), difference);
        }
    }
    if !fields.is_empty() {
        changes.insert("fields".into(), json!({ "changed": fields }));
    }
    Value::Object(changes)
}

/// The entry of one collection, without the empty lists. `None` if all are empty.
fn entry<T: Into<Value>>(added: Vec<T>, changed: Vec<T>, removed: Vec<T>) -> Option<Value> {
    let lists: Map<String, Value> = [("added", added), ("changed", changed), ("removed", removed)]
        .into_iter()
        .filter(|(_, list)| !list.is_empty())
        .map(|(name, list)| (name.into(), list.into_iter().map(Into::into).collect()))
        .collect();
    (!lists.is_empty()).then_some(Value::Object(lists))
}

fn by_key(old: &Value, new: &Value) -> Option<Value> {
    let nothing = Map::new();
    let old = old.as_object().unwrap_or(&nothing);
    let new = new.as_object().unwrap_or(&nothing);
    let (mut added, mut changed) = (Vec::new(), Vec::new());
    for (key, value) in new {
        match old.get(key) {
            None => added.push(key.as_str()),
            Some(before) if before != value => changed.push(key.as_str()),
            Some(_) => {}
        }
    }
    let mut removed: Vec<_> = old
        .keys()
        .filter(|key| !new.contains_key(*key))
        .map(String::as_str)
        .collect();
    // The order of a map depends on a feature of serde_json that any crate can turn on.
    for list in [&mut added, &mut changed, &mut removed] {
        list.sort_unstable();
    }
    entry(added, changed, removed)
}

fn by_index(old: &Value, new: &Value) -> Option<Value> {
    let old = old.as_array().map_or(&[][..], Vec::as_slice);
    let new = new.as_array().map_or(&[][..], Vec::as_slice);
    let changed = (0..old.len().min(new.len()))
        .filter(|i| old[*i] != new[*i])
        .collect();
    entry(
        (old.len()..new.len()).collect(),
        changed,
        (new.len()..old.len()).collect(),
    )
}
