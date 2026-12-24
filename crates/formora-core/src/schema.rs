//! Checks JSON against the JSON Schema of an operation, and names the field that is wrong.
// Signatures only. The implementation of #125 makes this attribute a warning.
#![expect(unused_variables, reason = "not implemented")]
use crate::error::Error;
use serde_json::Value;

/// Accepts `value`, or says where it breaks `schema`.
///
/// It knows the keywords that `schemars` generates from Rust types: see `docs/operations.md`.
/// A plugin gives a schema without a Rust type, so this check cannot be left to `serde`.
pub fn check(schema: &Value, value: &Value) -> Result<(), Error> {
    todo!("#125: schema check")
}

/// The keywords in `schema` that [`check`] does not know, each as a JSON Pointer.
pub fn unknown_keywords(schema: &Value) -> Vec<String> {
    todo!("#125: schema keywords")
}
