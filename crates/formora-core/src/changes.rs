//! What differs between two states of a document. See `docs/operations.md`.
use serde_json::Value;

/// Compares two documents field by field without knowing their names, so that a collection
/// that the format gets later is reported too.
pub fn between(before: &Value, after: &Value) -> Value {
    let _ = (before, after);
    todo!("#126: changes")
}
