//! `diff.revisions`. See `docs/feedback.md`.
use crate::changes;
use crate::operation::{Operation, QueryContext, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(super) fn operations() -> [Operation; 1] {
    [Operation::query(
        "diff.revisions",
        "Compare two revisions of the project from its history",
        diff_revisions,
    )
    .example_after(
        [("scene.create", json!({"id": "box", "kind": "cube"}))],
        json!({"from": 1, "to": 1}),
    )]
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DiffRevisions {
    /// Starting revision number.
    from: u64,
    /// Ending revision number.
    to: u64,
}

#[derive(Serialize, JsonSchema)]
struct RevisionDiff {
    /// Starting revision number.
    from: u64,
    /// Ending revision number.
    to: u64,
    /// True when both revisions have identical scene documents.
    passed: bool,
    /// Structured differences between the two revisions, matching the operation `changes` format.
    changes: Value,
}

fn diff_revisions(cx: &mut QueryContext, input: DiffRevisions) -> Result<RevisionDiff> {
    let folder = cx.folder()?;
    let before = folder.revision_document(input.from, "/from")?;
    let after = folder.revision_document(input.to, "/to")?;
    let diff = changes::between(&before, &after);
    let passed = diff.as_object().is_none_or(|map| map.is_empty());
    Ok(RevisionDiff {
        from: input.from,
        to: input.to,
        passed,
        changes: diff,
    })
}
