//! Semantic scene diff, three-way merge, conflict resolution, and git merge driver support.
//! See `docs/merge.md`.
use crate::error::{Code, Error, did_you_mean, quoted, shortened_message};
use crate::files::same_file;
use crate::json::{pointer, value_from_slice};
use crate::operation::{
    EditContext, ExternalContext, Operation, QueryContext, Result, scene_invalid,
};
use crate::project::{
    AssetId, MAX_ASSET_BYTES, MAX_DOCUMENT_BYTES, SCHEMA_VERSION, document, history,
};
use crate::references::{self, Named, Referrer};
use crate::scene::Scene;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const ASSETS_DIR: &str = "assets";
const MAX_REPAIR_ITERS: usize = 1024;
const MAX_POINTER_DEPTH: usize = 64;

/// Classification of a merge conflict.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ConflictKind {
    ModifyModify,
    DeleteModify,
    AddAdd,
    Reference,
    Cycle,
}

/// One unresolved merge conflict stored in `project.json` under `conflicts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MergeConflict {
    /// Canonical RFC 6901 JSON Pointer path of the conflicted value.
    pub path: String,
    /// Kind of conflict.
    pub kind: ConflictKind,
    /// Value from the base document, or `null` when absent.
    pub base: Value,
    /// Value from `ours`, or `null` when absent.
    pub ours: Value,
    /// Value from `theirs`, or `null` when absent.
    pub theirs: Value,
}

/// Classification of one diff entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiffKind {
    Added,
    Removed,
    Changed,
}

/// One field-level difference between two project documents.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct DiffEntry {
    /// Canonical RFC 6901 JSON Pointer path.
    pub path: String,
    /// Whether the path was added, removed, or changed.
    pub kind: DiffKind,
    /// Value in `left`, omitted when added.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left: Option<Value>,
    /// Value in `right`, omitted when removed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right: Option<Value>,
}

/// Result of `diff.projects`.
#[derive(Serialize, JsonSchema)]
pub struct ProjectDiff {
    /// True when both projects have identical content (ignoring `revision`).
    pub passed: bool,
    /// Total number of differing entries.
    pub total: usize,
    /// Field-level differences sorted by JSON Pointer path.
    pub entries: Vec<DiffEntry>,
    /// Asset SHA-256 hashes present only in `left/assets/`.
    pub left_only_assets: Vec<String>,
    /// Asset SHA-256 hashes present only in `right/assets/`.
    pub right_only_assets: Vec<String>,
}

/// Result of `merge.run`.
#[derive(Serialize, JsonSchema)]
pub struct MergeResult {
    /// True when zero conflicts remain.
    pub passed: bool,
    /// Number of unresolved conflicts recorded in the output document.
    pub conflict_count: usize,
    /// Output project folder or file path.
    pub output: String,
    /// Unresolved conflicts sorted by canonical JSON Pointer path.
    pub conflicts: Vec<MergeConflict>,
    /// Number of asset files copied into the output project (0 in `--file` mode).
    pub assets_copied: usize,
}

/// Which recorded side to apply when resolving a conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TakeSide {
    Base,
    Ours,
    Theirs,
}

/// Result of `merge.resolve`.
#[derive(Serialize, JsonSchema)]
pub struct ResolveResult {
    /// JSON Pointer path of the resolved conflict.
    pub conflict: String,
    /// Number of unresolved conflicts still remaining.
    pub remaining_conflicts: usize,
    /// Remaining conflict paths sorted canonically.
    pub remaining: Vec<String>,
}

// ---- operations ----

pub(crate) fn operations() -> [Operation; 3] {
    [
        Operation::query(
            "diff.projects",
            "Compare two project folders by ID and field-level JSON Pointer",
            diff_projects_op,
        )
        .without_project()
        .example(json!({"left": "project-empty", "right": "project-empty"})),
        Operation::external(
            "merge.run",
            "Three-way merge of project folders or single JSON files (--file)",
            merge_run_op,
        )
        .without_project()
        .example(json!({
            "base": "project-empty",
            "ours": "project-empty",
            "theirs": "project-empty",
            "output": "merged.formora"
        })),
        Operation::edit(
            "merge.resolve",
            "Resolve one unresolved merge conflict using base, ours, theirs or a value",
            merge_resolve_op,
        )
        .example(json!({
            "conflict": "/entities/box/transform/translation",
            "take": "theirs"
        })),
    ]
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DiffProjectsInput {
    /// Path to the left `.formora` project folder.
    #[schemars(length(min = 1))]
    left: PathBuf,
    /// Path to the right `.formora` project folder.
    #[schemars(length(min = 1))]
    right: PathBuf,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MergeRunInput {
    /// Base project folder, or base JSON file when `file` is true.
    #[schemars(length(min = 1))]
    base: PathBuf,
    /// Ours project folder, or ours JSON file when `file` is true.
    #[schemars(length(min = 1))]
    ours: PathBuf,
    /// Theirs project folder, or theirs JSON file when `file` is true.
    #[schemars(length(min = 1))]
    theirs: PathBuf,
    /// Output project folder (required in folder mode). In `--file` mode, updates `ours` in place when omitted.
    #[schemars(length(min = 1))]
    output: Option<PathBuf>,
    /// Allow overwriting an existing output folder or file. Defaults to false.
    #[serde(default)]
    overwrite: bool,
    /// Single-file git merge driver mode: treat base, ours, theirs as JSON document files. Defaults to false.
    #[serde(default)]
    file: bool,
}

fn present_value<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MergeResolveInput {
    /// JSON Pointer path of the conflict to resolve (must exist in `conflicts`).
    #[schemars(length(min = 1))]
    conflict: String,
    /// Take the recorded value from `base`, `ours`, or `theirs`. Cannot be combined with `value`.
    take: Option<TakeSide>,
    /// Explicit JSON replacement value (`null` deletes a map entry or unsets an optional field). Cannot be combined with `take`.
    #[serde(default, deserialize_with = "present_value")]
    value: Option<Value>,
}

fn diff_projects_op(_: &mut QueryContext, input: DiffProjectsInput) -> Result<ProjectDiff> {
    let (left_doc, left_ver) = read_document(&input.left, false, "/left")?;
    let (right_doc, right_ver) = read_document(&input.right, false, "/right")?;
    let version = check_matching_versions(&[("left", left_ver), ("right", right_ver)])?;
    if version != u64::from(SCHEMA_VERSION) {
        return Err(unsupported_version(version));
    }
    let entries = diff_documents(&left_doc, &right_doc);
    let left_assets = list_asset_ids(&input.left);
    let right_assets = list_asset_ids(&input.right);
    let left_only_assets: Vec<String> = left_assets
        .difference(&right_assets)
        .map(ToString::to_string)
        .collect();
    let right_only_assets: Vec<String> = right_assets
        .difference(&left_assets)
        .map(ToString::to_string)
        .collect();
    let total = entries.len();
    Ok(ProjectDiff {
        passed: total == 0,
        total,
        entries,
        left_only_assets,
        right_only_assets,
    })
}

fn merge_run_op(_: &mut ExternalContext, input: MergeRunInput) -> Result<MergeResult> {
    let (base_doc, base_ver) = read_document(&input.base, input.file, "/base")?;
    let (ours_doc, ours_ver) = read_document(&input.ours, input.file, "/ours")?;
    let (theirs_doc, theirs_ver) = read_document(&input.theirs, input.file, "/theirs")?;
    let version = check_matching_versions(&[
        ("base", base_ver),
        ("ours", ours_ver),
        ("theirs", theirs_ver),
    ])?;
    if !input.file && version != u64::from(SCHEMA_VERSION) {
        return Err(unsupported_version(version));
    }

    let output_path = if input.file {
        if let Some(ref explicit) = input.output {
            if explicit.symlink_metadata().is_ok() && !input.overwrite {
                return Err(output_exists(explicit));
            }
            explicit.clone()
        } else {
            input.ours.clone()
        }
    } else {
        let Some(ref out) = input.output else {
            return Err(Error::new(
                Code::InputInvalid,
                "/output",
                "output is required in project-folder mode",
            )
            .hint("pass --output <merged.formora> or use --file true"));
        };
        if out.symlink_metadata().is_ok() {
            if !input.overwrite {
                return Err(output_exists(out));
            }
            for (label, src) in [
                ("base", &input.base),
                ("ours", &input.ours),
                ("theirs", &input.theirs),
            ] {
                if same_file(out, src) {
                    return Err(Error::new(
                        Code::InputInvalid,
                        "/output",
                        format!("output cannot overwrite source project {label}"),
                    )
                    .hint("choose a different output folder"));
                }
            }
        }
        out.clone()
    };

    let (mut merged, mut conflicts) = merge_documents(&base_doc, &ours_doc, &theirs_doc);
    let base_rev = base_doc["revision"].as_u64().unwrap_or(0);
    let ours_rev = ours_doc["revision"].as_u64().unwrap_or(0);
    let theirs_rev = theirs_doc["revision"].as_u64().unwrap_or(0);
    let out_rev = base_rev.max(ours_rev).max(theirs_rev).saturating_add(1);
    if let Some(obj) = merged.as_object_mut() {
        obj.insert("schema_version".into(), json!(version));
        obj.insert("revision".into(), json!(out_rev));
    }

    // Post-merge integrity checks only apply to Formora schema v2 scene documents.
    if version == u64::from(SCHEMA_VERSION) {
        repair_integrity(
            &base_doc,
            &ours_doc,
            &theirs_doc,
            &mut merged,
            &mut conflicts,
        );
    }

    // Persist conflicts in canonical BTreeMap order (omitted when empty).
    if let Some(obj) = merged.as_object_mut() {
        if conflicts.is_empty() {
            obj.remove("conflicts");
        } else {
            let map: Map<String, Value> = conflicts
                .iter()
                .map(|(k, v)| {
                    let mut val = serde_json::to_value(v).unwrap_or(Value::Null);
                    val.sort_all_objects();
                    (k.clone(), val)
                })
                .collect();
            obj.insert("conflicts".into(), Value::Object(map));
        }
    }
    merged.sort_all_objects();
    let doc_bytes = document::to_bytes(&merged)?;

    let assets_copied = if input.file {
        write_file_atomic(&output_path, &doc_bytes)?;
        0
    } else {
        let sources = [input.base.clone(), input.ours.clone(), input.theirs.clone()];
        let assets = collect_required_assets(&merged, &conflicts, &sources)?;
        let count = assets.len();
        write_project_folder(&output_path, &doc_bytes, &assets, input.overwrite)?;
        count
    };

    let conflict_list: Vec<MergeConflict> = conflicts.into_values().collect();
    let conflict_count = conflict_list.len();
    Ok(MergeResult {
        passed: conflict_count == 0,
        conflict_count,
        output: output_path.display().to_string(),
        conflicts: conflict_list,
        assets_copied,
    })
}

fn merge_resolve_op(cx: &mut EditContext, input: MergeResolveInput) -> Result<ResolveResult> {
    if input.take.is_none() && input.value.is_none() {
        return Err(
            Error::new(Code::InputInvalid, "/take", "provide either take or value")
                .hint("use --take base|ours|theirs or --value <json>"),
        );
    }
    if input.take.is_some() && input.value.is_some() {
        return Err(Error::new(
            Code::InputInvalid,
            "/value",
            "cannot combine take and value",
        )
        .hint("pass only one of --take or --value"));
    }
    let Some(conflict) = cx.scene().conflicts.get(&input.conflict).cloned() else {
        let hint = did_you_mean(
            &input.conflict,
            cx.scene().conflicts.keys().map(String::as_str),
        );
        let hint = if hint.is_empty() {
            "inspect project.json conflicts for available paths".to_owned()
        } else {
            hint
        };
        return Err(Error::new(
            Code::MergeConflictNotFound,
            "/conflict",
            format!("no unresolved conflict at {}", quoted(&input.conflict)),
        )
        .hint(hint));
    };

    let chosen = match (input.take, input.value) {
        (Some(TakeSide::Base), None) => conflict.base.clone(),
        (Some(TakeSide::Ours), None) => conflict.ours.clone(),
        (Some(TakeSide::Theirs), None) => conflict.theirs.clone(),
        (None, Some(val)) => val,
        _ => {
            return Err(Error::new(
                Code::InputInvalid,
                "/take",
                "provide either take or value",
            ));
        }
    };

    let segments = parse_json_pointer(&input.conflict)?;
    let mut doc = document::of(cx.scene());
    apply_pointer_value(&mut doc, &segments, chosen)?;

    // Remove the resolved conflict entry (omit `conflicts` when empty).
    if let Some(conflicts_map) = doc.get_mut("conflicts").and_then(Value::as_object_mut) {
        conflicts_map.remove(&input.conflict);
        if conflicts_map.is_empty() {
            if let Some(root) = doc.as_object_mut() {
                root.remove("conflicts");
            }
        }
    }

    // Reconstruct scene while preserving the project folder path for stored asset handles.
    let folder = cx
        .folder_path()
        .unwrap_or_else(|| existing_mesh_folder(cx.scene()));
    let new_scene = document::to_scene(doc, &folder)?;
    new_scene.validate().map_err(scene_invalid)?;

    let remaining: Vec<String> = new_scene.conflicts.keys().cloned().collect();
    let remaining_conflicts = remaining.len();
    *cx.scene_mut() = new_scene;

    Ok(ResolveResult {
        conflict: input.conflict,
        remaining_conflicts,
        remaining,
    })
}

fn existing_mesh_folder(scene: &Scene) -> Arc<Path> {
    scene
        .mesh_assets
        .values()
        .find_map(|h| h.stored_folder())
        .unwrap_or_else(|| Arc::from(Path::new(".")))
}

// ---- diff ----

/// Returns true when two optional values represent the same JSON content (preserving `-0.0` bits).
fn same_opt(a: Option<&Value>, b: Option<&Value>) -> bool {
    history::same(a, b)
}

fn is_atomic_object(path: &str, values: &[&Value]) -> bool {
    if let Some(rest) = path.strip_prefix("/mesh_assets/") {
        if !rest.is_empty() && !rest.contains('/') {
            return true;
        }
    }
    // Tagged enum objects whose `"kind"` differs must be treated as atomic values.
    let mut seen_kind: Option<&str> = None;
    let mut any_kind = false;
    for v in values {
        if let Some(kind) = v.get("kind").and_then(Value::as_str) {
            any_kind = true;
            if let Some(prev) = seen_kind {
                if prev != kind {
                    return true;
                }
            } else {
                seen_kind = Some(kind);
            }
        } else if any_kind {
            return true;
        }
    }
    false
}

fn is_empty_normalized(key: &str, val: Option<&Value>) -> bool {
    match val {
        None => true,
        Some(Value::Null) => true,
        Some(Value::Object(map)) if map.is_empty() && document::is_omittable_map(key) => true,
        _ => false,
    }
}

fn normalize_top_field<'a>(
    key: &str,
    val: Option<&'a Value>,
    empty_map: &'a Value,
) -> Option<&'a Value> {
    if document::is_omittable_map(key) {
        match val {
            None | Some(Value::Null) => Some(empty_map),
            Some(v) => Some(v),
        }
    } else if is_empty_normalized(key, val) {
        None
    } else {
        val
    }
}

/// Computes canonical field-level differences between two project documents (ignoring `revision`).
pub fn diff_documents(left: &Value, right: &Value) -> Vec<DiffEntry> {
    let mut out = Vec::new();
    let (Some(l_map), Some(r_map)) = (left.as_object(), right.as_object()) else {
        if !history::identical(left, right) {
            out.push(DiffEntry {
                path: String::new(),
                kind: DiffKind::Changed,
                left: Some(left.clone()),
                right: Some(right.clone()),
            });
        }
        return out;
    };
    let empty_map = Value::Object(Map::new());
    let keys: BTreeSet<&String> = l_map
        .keys()
        .chain(r_map.keys())
        .filter(|k| k.as_str() != "revision")
        .collect();
    for key in keys {
        let lv = normalize_top_field(key, l_map.get(key), &empty_map);
        let rv = normalize_top_field(key, r_map.get(key), &empty_map);
        let path = pointer("", key);
        diff_value(&path, lv, rv, &mut out);
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

fn diff_value(path: &str, left: Option<&Value>, right: Option<&Value>, out: &mut Vec<DiffEntry>) {
    if same_opt(left, right) {
        return;
    }
    match (left, right) {
        (None, Some(r)) => out.push(DiffEntry {
            path: path.to_owned(),
            kind: DiffKind::Added,
            left: None,
            right: Some(r.clone()),
        }),
        (Some(l), None) => out.push(DiffEntry {
            path: path.to_owned(),
            kind: DiffKind::Removed,
            left: Some(l.clone()),
            right: None,
        }),
        (Some(l @ Value::Object(lm)), Some(r @ Value::Object(rm)))
            if !is_atomic_object(path, &[l, r]) =>
        {
            let keys: BTreeSet<&String> = lm.keys().chain(rm.keys()).collect();
            for key in keys {
                let child = pointer(path, key);
                diff_value(&child, lm.get(key), rm.get(key), out);
            }
        }
        (Some(l), Some(r)) => out.push(DiffEntry {
            path: path.to_owned(),
            kind: DiffKind::Changed,
            left: Some(l.clone()),
            right: Some(r.clone()),
        }),
        (None, None) => {}
    }
}

// ---- 3-way merge ----

/// Performs a deterministic, symmetric three-way field-level merge of JSON project documents.
pub fn merge_documents(
    base: &Value,
    ours: &Value,
    theirs: &Value,
) -> (Value, BTreeMap<String, MergeConflict>) {
    let mut conflicts = BTreeMap::new();
    let (Some(b_map), Some(o_map), Some(t_map)) =
        (base.as_object(), ours.as_object(), theirs.as_object())
    else {
        let merged = merge_value("", Some(base), Some(ours), Some(theirs), &mut conflicts)
            .unwrap_or(Value::Null);
        return (merged, conflicts);
    };
    let empty_map = Value::Object(Map::new());
    let keys: BTreeSet<&String> = b_map
        .keys()
        .chain(o_map.keys())
        .chain(t_map.keys())
        .filter(|k| !matches!(k.as_str(), "revision" | "conflicts"))
        .collect();
    let mut out = Map::new();
    for key in keys {
        let bv = normalize_top_field(key, b_map.get(key), &empty_map);
        let ov = normalize_top_field(key, o_map.get(key), &empty_map);
        let tv = normalize_top_field(key, t_map.get(key), &empty_map);
        let path = pointer("", key);
        if let Some(val) = merge_value(&path, bv, ov, tv, &mut conflicts) {
            if !is_empty_normalized(key, Some(&val)) {
                out.insert(key.clone(), val);
            }
        }
    }
    (Value::Object(out), conflicts)
}

fn val_or_null(v: Option<&Value>) -> Value {
    v.cloned().unwrap_or(Value::Null)
}

fn merge_value(
    path: &str,
    base: Option<&Value>,
    ours: Option<&Value>,
    theirs: Option<&Value>,
    conflicts: &mut BTreeMap<String, MergeConflict>,
) -> Option<Value> {
    if same_opt(ours, theirs) {
        return ours.cloned();
    }
    if same_opt(base, ours) {
        return theirs.cloned();
    }
    if same_opt(base, theirs) {
        return ours.cloned();
    }

    // All three are pairwise distinct.
    match (base, ours, theirs) {
        (Some(b), o, t) if o.is_none() || t.is_none() => {
            conflicts.insert(
                path.to_owned(),
                MergeConflict {
                    path: path.to_owned(),
                    kind: ConflictKind::DeleteModify,
                    base: b.clone(),
                    ours: val_or_null(o),
                    theirs: val_or_null(t),
                },
            );
            Some(b.clone())
        }
        (None, Some(o), Some(t)) => {
            conflicts.insert(
                path.to_owned(),
                MergeConflict {
                    path: path.to_owned(),
                    kind: ConflictKind::AddAdd,
                    base: Value::Null,
                    ours: o.clone(),
                    theirs: t.clone(),
                },
            );
            None
        }
        (Some(b @ Value::Object(bm)), Some(o @ Value::Object(om)), Some(t @ Value::Object(tm)))
            if !is_atomic_object(path, &[b, o, t]) =>
        {
            let keys: BTreeSet<&String> = bm.keys().chain(om.keys()).chain(tm.keys()).collect();
            let mut out = Map::new();
            for key in keys {
                let child = pointer(path, key);
                if let Some(val) =
                    merge_value(&child, bm.get(key), om.get(key), tm.get(key), conflicts)
                {
                    out.insert(key.clone(), val);
                }
            }
            Some(Value::Object(out))
        }
        (b, o, t) => {
            conflicts.insert(
                path.to_owned(),
                MergeConflict {
                    path: path.to_owned(),
                    kind: ConflictKind::ModifyModify,
                    base: val_or_null(b),
                    ours: val_or_null(o),
                    theirs: val_or_null(t),
                },
            );
            b.cloned()
        }
    }
}

// ---- post-merge integrity repair ----

fn repair_integrity(
    base: &Value,
    ours: &Value,
    theirs: &Value,
    merged: &mut Value,
    conflicts: &mut BTreeMap<String, MergeConflict>,
) {
    repair_references(base, ours, theirs, merged, conflicts);
    repair_parent_cycles(base, ours, theirs, merged, conflicts);
    repair_instance_cycles(base, ours, theirs, merged, conflicts);
    repair_door_agreement(base, ours, theirs, merged, conflicts);
}

fn find_cycle_entities(merged: &Value) -> BTreeSet<String> {
    let mut cycle = BTreeSet::new();
    let Some(entities) = merged.get("entities").and_then(Value::as_object) else {
        return cycle;
    };
    let mut done = BTreeSet::new();
    for start in entities.keys() {
        if done.contains(start) {
            continue;
        }
        let mut stack: Vec<String> = Vec::new();
        let mut positions: BTreeMap<String, usize> = BTreeMap::new();
        let mut cursor = Some(start.clone());
        while let Some(id) = cursor {
            if let Some(&pos) = positions.get(&id) {
                for node in &stack[pos..] {
                    cycle.insert(node.clone());
                }
                break;
            }
            if done.contains(&id) {
                break;
            }
            positions.insert(id.clone(), stack.len());
            stack.push(id.clone());
            cursor = entities
                .get(&id)
                .and_then(|e| e.get("parent"))
                .and_then(Value::as_str)
                .filter(|p| entities.contains_key(*p))
                .map(ToOwned::to_owned);
        }
        for node in stack {
            done.insert(node);
        }
    }
    cycle
}

fn entity_parent(doc: &Value, id: &str) -> Value {
    doc.get("entities")
        .and_then(|m| m.get(id))
        .and_then(|e| e.get("parent"))
        .cloned()
        .unwrap_or(Value::Null)
}

fn repair_parent_cycles(
    base: &Value,
    ours: &Value,
    theirs: &Value,
    merged: &mut Value,
    conflicts: &mut BTreeMap<String, MergeConflict>,
) {
    for _ in 0..MAX_REPAIR_ITERS {
        let cycle = find_cycle_entities(merged);
        if cycle.is_empty() {
            break;
        }
        let changed: Vec<String> = cycle
            .iter()
            .filter(|id| {
                let bp = entity_parent(base, id);
                let mp = entity_parent(merged, id);
                !history::identical(&bp, &mp)
            })
            .cloned()
            .collect();

        let targets_are_changed = !changed.is_empty();
        let targets = if targets_are_changed {
            changed
        } else {
            cycle.into_iter().take(1).collect()
        };
        for id in targets {
            let bp = entity_parent(base, &id);
            let revert_to = if targets_are_changed {
                bp.clone()
            } else {
                Value::Null
            };
            if let Some(ent) = merged
                .get_mut("entities")
                .and_then(|m| m.get_mut(&id))
                .and_then(Value::as_object_mut)
            {
                ent.insert("parent".into(), revert_to);
            }
            let path = format!("{}/parent", pointer("/entities", &id));
            conflicts.insert(
                path.clone(),
                MergeConflict {
                    path,
                    kind: ConflictKind::Cycle,
                    base: bp,
                    ours: entity_parent(ours, &id),
                    theirs: entity_parent(theirs, &id),
                },
            );
        }
    }
}

fn repair_instance_cycles(
    base: &Value,
    ours: &Value,
    theirs: &Value,
    merged: &mut Value,
    conflicts: &mut BTreeMap<String, MergeConflict>,
) {
    if merged
        .get("collections")
        .and_then(Value::as_object)
        .is_none_or(Map::is_empty)
    {
        return;
    }
    let dummy: Arc<Path> = Arc::from(Path::new("."));
    let Ok(scene) = document::to_scene(merged.clone(), &dummy) else {
        return;
    };
    if crate::instances::check(&scene).is_ok() {
        return;
    }
    // Revert all collection definitions that changed from base (symmetric under swap).
    let keys: BTreeSet<String> = merged
        .get("collections")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    for id in keys {
        let bv = base.get("collections").and_then(|m| m.get(&id));
        let mv = merged.get("collections").and_then(|m| m.get(&id));
        if !same_opt(bv, mv) {
            let path = pointer("/collections", &id);
            conflicts.insert(
                path.clone(),
                MergeConflict {
                    path,
                    kind: ConflictKind::Cycle,
                    base: val_or_null(bv),
                    ours: val_or_null(ours.get("collections").and_then(|m| m.get(&id))),
                    theirs: val_or_null(theirs.get("collections").and_then(|m| m.get(&id))),
                },
            );
            if let Some(cols) = merged.get_mut("collections").and_then(Value::as_object_mut) {
                match bv {
                    Some(val) => {
                        cols.insert(id, val.clone());
                    }
                    None => {
                        cols.remove(&id);
                    }
                }
            }
        }
    }
}

fn collection_name(named: Named) -> &'static str {
    match named {
        Named::Entity => "entities",
        Named::Mesh => "mesh_assets",
        Named::Material => "materials",
        Named::Collection => "collections",
    }
}

fn collection_contains(doc: &Value, col: &str, id: &str) -> bool {
    doc.get(col)
        .and_then(Value::as_object)
        .is_some_and(|m| m.contains_key(id))
}

fn collect_missing_targets(merged: &Value) -> BTreeSet<(String, String)> {
    let mut missing = BTreeSet::new();
    let dummy: Arc<Path> = Arc::from(Path::new("."));
    let Ok(scene) = document::to_scene(merged.clone(), &dummy) else {
        return missing;
    };
    references::each(&scene, |_from, named, target| {
        let col = collection_name(named);
        if !collection_contains(merged, col, target) {
            missing.insert((col.to_owned(), target.to_owned()));
        }
    });
    for mesh_col in ["mesh_selections", "shape_keys", "skin_bindings"] {
        if let Some(map) = merged.get(mesh_col).and_then(Value::as_object) {
            for mesh_id in map.keys() {
                if !collection_contains(merged, "mesh_assets", mesh_id) {
                    missing.insert(("mesh_assets".to_owned(), mesh_id.clone()));
                }
            }
        }
    }
    for ent_col in [
        "physics_bodies",
        "physics_colliders",
        "characters",
        "modifiers",
    ] {
        if let Some(map) = merged.get(ent_col).and_then(Value::as_object) {
            for ent_id in map.keys() {
                if !collection_contains(merged, "entities", ent_id) {
                    missing.insert(("entities".to_owned(), ent_id.clone()));
                }
            }
        }
    }
    missing
}

fn repair_references(
    base: &Value,
    ours: &Value,
    theirs: &Value,
    merged: &mut Value,
    conflicts: &mut BTreeMap<String, MergeConflict>,
) {
    for _ in 0..MAX_REPAIR_ITERS {
        let missing = collect_missing_targets(merged);
        if missing.is_empty() {
            break;
        }
        let mut progressed = false;
        let mut unrecoverable = BTreeSet::new();
        for (col, id) in missing {
            if let Some(base_item) = base.get(&col).and_then(|m| m.get(&id)) {
                if let Some(root) = merged.as_object_mut() {
                    let map = root
                        .entry(col.clone())
                        .or_insert_with(|| Value::Object(Map::new()));
                    if let Some(obj) = map.as_object_mut() {
                        obj.insert(id.clone(), base_item.clone());
                    }
                }
                let path = pointer(&format!("/{col}"), &id);
                conflicts.insert(
                    path.clone(),
                    MergeConflict {
                        path,
                        kind: ConflictKind::Reference,
                        base: base_item.clone(),
                        ours: val_or_null(ours.get(&col).and_then(|m| m.get(&id))),
                        theirs: val_or_null(theirs.get(&col).and_then(|m| m.get(&id))),
                    },
                );
                progressed = true;
            } else {
                unrecoverable.insert((col, id));
            }
        }
        if !unrecoverable.is_empty()
            && revert_referrers_to_missing(&unrecoverable, base, ours, theirs, merged, conflicts)
        {
            progressed = true;
        }
        if !progressed {
            break;
        }
    }
}

fn revert_referrers_to_missing(
    missing: &BTreeSet<(String, String)>,
    base: &Value,
    ours: &Value,
    theirs: &Value,
    merged: &mut Value,
    conflicts: &mut BTreeMap<String, MergeConflict>,
) -> bool {
    let dummy: Arc<Path> = Arc::from(Path::new("."));
    let Ok(scene) = document::to_scene(merged.clone(), &dummy) else {
        return false;
    };
    let mut bad_entities = BTreeSet::new();
    let mut bad_parents = BTreeSet::new();
    let mut bad_materials = BTreeSet::new();
    let mut clear_active_camera = false;
    let mut bad_collections = BTreeSet::new();

    references::each(&scene, |from, named, target| {
        let col = collection_name(named);
        if !missing.contains(&(col.to_owned(), target.to_owned())) {
            return;
        }
        match from {
            Referrer::Entity(id) => match named {
                Named::Entity => {
                    bad_parents.insert(id.to_owned());
                }
                Named::Material => {
                    bad_materials.insert(id.to_owned());
                }
                _ => {
                    bad_entities.insert(id.to_owned());
                }
            },
            Referrer::ActiveCamera => clear_active_camera = true,
            Referrer::Collection(id) => {
                bad_collections.insert(id.to_owned());
            }
            _ => {}
        }
    });

    let mut changed = false;
    for id in bad_parents {
        let path = format!("{}/parent", pointer("/entities", &id));
        if let Some(ent) = merged
            .get_mut("entities")
            .and_then(|m| m.get_mut(&id))
            .and_then(Value::as_object_mut)
        {
            let bp = entity_parent(base, &id);
            ent.insert("parent".into(), bp.clone());
            conflicts.insert(
                path.clone(),
                MergeConflict {
                    path,
                    kind: ConflictKind::Reference,
                    base: bp,
                    ours: entity_parent(ours, &id),
                    theirs: entity_parent(theirs, &id),
                },
            );
            changed = true;
        }
    }
    for id in bad_materials {
        let path = format!("{}/content/material", pointer("/entities", &id));
        let bv = base
            .get("entities")
            .and_then(|m| m.get(&id))
            .and_then(|e| e.get("content"))
            .and_then(|c| c.get("material"))
            .cloned()
            .unwrap_or(Value::Null);
        let ov = ours
            .get("entities")
            .and_then(|m| m.get(&id))
            .and_then(|e| e.get("content"))
            .and_then(|c| c.get("material"))
            .cloned()
            .unwrap_or(Value::Null);
        let tv = theirs
            .get("entities")
            .and_then(|m| m.get(&id))
            .and_then(|e| e.get("content"))
            .and_then(|c| c.get("material"))
            .cloned()
            .unwrap_or(Value::Null);
        if let Some(content) = merged
            .get_mut("entities")
            .and_then(|m| m.get_mut(&id))
            .and_then(|e| e.get_mut("content"))
            .and_then(Value::as_object_mut)
        {
            content.insert("material".into(), bv.clone());
            conflicts.insert(
                path.clone(),
                MergeConflict {
                    path,
                    kind: ConflictKind::Reference,
                    base: bv,
                    ours: ov,
                    theirs: tv,
                },
            );
            changed = true;
        }
    }
    for id in bad_entities {
        let path = pointer("/entities", &id);
        let bv = val_or_null(base.get("entities").and_then(|m| m.get(&id)));
        let ov = val_or_null(ours.get("entities").and_then(|m| m.get(&id)));
        let tv = val_or_null(theirs.get("entities").and_then(|m| m.get(&id)));
        if let Some(ents) = merged.get_mut("entities").and_then(Value::as_object_mut) {
            ents.remove(&id);
            conflicts.insert(
                path.clone(),
                MergeConflict {
                    path,
                    kind: ConflictKind::Reference,
                    base: bv,
                    ours: ov,
                    theirs: tv,
                },
            );
            changed = true;
        }
    }
    if clear_active_camera {
        let bv = base.get("active_camera").cloned().unwrap_or(Value::Null);
        if let Some(root) = merged.as_object_mut() {
            root.insert("active_camera".into(), bv.clone());
            conflicts.insert(
                "/active_camera".into(),
                MergeConflict {
                    path: "/active_camera".into(),
                    kind: ConflictKind::Reference,
                    base: bv,
                    ours: ours.get("active_camera").cloned().unwrap_or(Value::Null),
                    theirs: theirs.get("active_camera").cloned().unwrap_or(Value::Null),
                },
            );
            changed = true;
        }
    }
    for id in bad_collections {
        let path = pointer("/collections", &id);
        let bv = base.get("collections").and_then(|m| m.get(&id)).cloned();
        if let Some(cols) = merged.get_mut("collections").and_then(Value::as_object_mut) {
            match bv {
                Some(ref val) => {
                    cols.insert(id.clone(), val.clone());
                }
                None => {
                    cols.remove(&id);
                }
            }
            conflicts.insert(
                path.clone(),
                MergeConflict {
                    path,
                    kind: ConflictKind::Reference,
                    base: bv.unwrap_or(Value::Null),
                    ours: val_or_null(ours.get("collections").and_then(|m| m.get(&id))),
                    theirs: val_or_null(theirs.get("collections").and_then(|m| m.get(&id))),
                },
            );
            changed = true;
        }
    }
    changed
}

fn repair_door_agreement(
    base: &Value,
    ours: &Value,
    theirs: &Value,
    merged: &mut Value,
    conflicts: &mut BTreeMap<String, MergeConflict>,
) {
    let dummy: Arc<Path> = Arc::from(Path::new("."));
    let Ok(scene) = document::to_scene(merged.clone(), &dummy) else {
        return;
    };
    let mut bad_doors = Vec::new();
    for (id, door) in &scene.doors {
        if let Some(entity) = scene.entities.get(&door.entity) {
            if !door.agrees_with(&entity.transform) {
                bad_doors.push((id.clone(), door.entity.clone()));
            }
        }
    }
    for (door_id, _entity_id) in bad_doors {
        let path = format!("{}/progress", pointer("/doors", &door_id));
        let bv = base
            .get("doors")
            .and_then(|m| m.get(&door_id))
            .and_then(|d| d.get("progress"))
            .cloned()
            .unwrap_or(Value::Null);
        let ov = ours
            .get("doors")
            .and_then(|m| m.get(&door_id))
            .and_then(|d| d.get("progress"))
            .cloned()
            .unwrap_or(Value::Null);
        let tv = theirs
            .get("doors")
            .and_then(|m| m.get(&door_id))
            .and_then(|d| d.get("progress"))
            .cloned()
            .unwrap_or(Value::Null);
        if let Some(door) = merged
            .get_mut("doors")
            .and_then(|m| m.get_mut(&door_id))
            .and_then(Value::as_object_mut)
        {
            if !bv.is_null() {
                door.insert("progress".into(), bv.clone());
            }
        }
        conflicts.entry(path.clone()).or_insert(MergeConflict {
            path,
            kind: ConflictKind::ModifyModify,
            base: bv,
            ours: ov,
            theirs: tv,
        });
    }
}

// ---- JSON Pointer application for merge.resolve ----

fn parse_json_pointer(raw: &str) -> Result<Vec<String>> {
    let Some(rest) = raw.strip_prefix('/') else {
        return Err(Error::new(
            Code::InputInvalid,
            "/conflict",
            "conflict path must be a non-empty JSON Pointer starting with '/'",
        ));
    };
    let mut parts = Vec::new();
    for seg in rest.split('/') {
        let mut decoded = String::with_capacity(seg.len());
        let mut chars = seg.chars();
        while let Some(c) = chars.next() {
            if c == '~' {
                match chars.next() {
                    Some('0') => decoded.push('~'),
                    Some('1') => decoded.push('/'),
                    _ => {
                        return Err(Error::new(
                            Code::InputInvalid,
                            "/conflict",
                            "invalid '~' escape in JSON Pointer",
                        ));
                    }
                }
            } else {
                decoded.push(c);
            }
        }
        parts.push(decoded);
    }
    if parts.len() > MAX_POINTER_DEPTH {
        return Err(Error::new(
            Code::InputInvalid,
            "/conflict",
            "JSON Pointer nesting exceeds limit",
        ));
    }
    Ok(parts)
}

fn apply_pointer_value(doc: &mut Value, segments: &[String], value: Value) -> Result<()> {
    let Some((last, parents)) = segments.split_last() else {
        return Err(Error::new(
            Code::InputInvalid,
            "/conflict",
            "conflict path cannot be empty",
        ));
    };

    // Deleting a top-level map entry (e.g. `/entities/chair` or `/collections/shared` with `null`).
    if value.is_null() && parents.len() == 1 {
        let top = &parents[0];
        if let Some(root) = doc.as_object_mut() {
            match root.get_mut(top) {
                Some(Value::Object(map)) => {
                    map.remove(last);
                    if map.is_empty() && document::is_omittable_map(top) {
                        root.remove(top);
                    }
                    return Ok(());
                }
                None if document::is_omittable_map(top) => return Ok(()),
                _ => {}
            }
        }
    }
    // Unsetting an omittable top-level field with `null`.
    if value.is_null()
        && parents.is_empty()
        && (document::is_omittable_opt(last) || document::is_omittable_map(last))
    {
        if let Some(root) = doc.as_object_mut() {
            root.remove(last);
        }
        return Ok(());
    }

    let mut cur = doc;
    for (idx, seg) in parents.iter().enumerate() {
        match cur {
            Value::Object(obj) => {
                if !obj.contains_key(seg) {
                    if idx == 0 && document::is_omittable_map(seg) {
                        obj.insert(seg.clone(), Value::Object(Map::new()));
                    } else {
                        return Err(Error::new(
                            Code::SceneInvalid,
                            "",
                            format!("parent object missing at segment {}", quoted(seg)),
                        ));
                    }
                }
                cur = obj.get_mut(seg).ok_or_else(|| {
                    Error::new(
                        Code::SceneInvalid,
                        "",
                        format!("missing segment {}", quoted(seg)),
                    )
                })?;
            }
            Value::Array(arr) => {
                let index: usize = seg.parse().map_err(|_| {
                    Error::new(
                        Code::InputInvalid,
                        "/conflict",
                        format!("expected array index, got {}", quoted(seg)),
                    )
                })?;
                cur = arr.get_mut(index).ok_or_else(|| {
                    Error::new(
                        Code::SceneInvalid,
                        "",
                        format!("array index {index} out of bounds"),
                    )
                })?;
            }
            _ => {
                return Err(Error::new(
                    Code::SceneInvalid,
                    "",
                    format!("cannot traverse non-container at segment {}", quoted(seg)),
                ));
            }
        }
    }

    if let Some(obj) = cur.as_object_mut() {
        obj.insert(last.clone(), value);
        Ok(())
    } else if let Some(arr) = cur.as_array_mut() {
        let index: usize = last.parse().map_err(|_| {
            Error::new(
                Code::InputInvalid,
                "/conflict",
                format!("expected array index, got {}", quoted(last)),
            )
        })?;
        let slot = arr.get_mut(index).ok_or_else(|| {
            Error::new(
                Code::SceneInvalid,
                "",
                format!("array index {index} out of bounds"),
            )
        })?;
        *slot = value;
        Ok(())
    } else {
        Err(Error::new(
            Code::SceneInvalid,
            "",
            format!("cannot set value at segment {}", quoted(last)),
        ))
    }
}

// ---- filesystem I/O & assets ----

fn read_bounded(path: &Path, limit: u64, field: &str) -> Result<Vec<u8>> {
    let meta = path.metadata().map_err(|err| {
        if matches!(
            err.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        ) {
            Error::new(
                Code::ProjectNotFound,
                field,
                format!("there is no project or file at {}", path.display()),
            )
        } else {
            Error::new(
                Code::ProjectIo,
                field,
                format!("cannot read {}: {err}", path.display()),
            )
        }
    })?;
    if !meta.is_file() {
        return Err(Error::new(
            Code::ProjectIo,
            field,
            format!("{} is not a regular file", path.display()),
        ));
    }
    if meta.len() > limit {
        return Err(Error::new(
            Code::LimitExceeded,
            field,
            format!("{} exceeds the limit of {limit} bytes", path.display()),
        ));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    let read = File::open(path)
        .map_err(|err| {
            Error::new(
                Code::ProjectIo,
                field,
                format!("cannot open {}: {err}", path.display()),
            )
        })?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| {
            Error::new(
                Code::ProjectIo,
                field,
                format!("cannot read {}: {err}", path.display()),
            )
        })?;
    if read as u64 > limit {
        return Err(Error::new(
            Code::LimitExceeded,
            field,
            format!("{} exceeds the limit of {limit} bytes", path.display()),
        ));
    }
    Ok(bytes)
}

fn read_document(path: &Path, file_mode: bool, field: &str) -> Result<(Value, u64)> {
    let doc_path = if file_mode {
        path.to_path_buf()
    } else {
        let meta = path.metadata().map_err(|err| {
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) {
                Error::new(
                    Code::ProjectNotFound,
                    field,
                    format!("there is no project at {}", path.display()),
                )
            } else {
                Error::new(
                    Code::ProjectIo,
                    field,
                    format!("cannot read {}: {err}", path.display()),
                )
            }
        })?;
        if !meta.is_dir() {
            return Err(Error::new(
                Code::ProjectNotFound,
                field,
                format!("{} is not a project folder", path.display()),
            )
            .hint("pass --file true for single JSON files"));
        }
        path.join(document::NAME)
    };
    let bytes = read_bounded(&doc_path, MAX_DOCUMENT_BYTES, field)?;
    let doc = value_from_slice(&bytes).map_err(|err| {
        Error::new(
            Code::ProjectCorrupt,
            field,
            shortened_message(&format!("{} is not valid JSON: {err}", doc_path.display())),
        )
    })?;
    if !doc.is_object() {
        return Err(Error::new(
            Code::ProjectCorrupt,
            field,
            format!("{} is not a JSON object", doc_path.display()),
        ));
    }
    let version = doc
        .get("schema_version")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            Error::new(
                Code::ProjectCorrupt,
                field,
                "schema_version is not a whole number",
            )
        })?;
    Ok((doc, version))
}

fn check_matching_versions(versions: &[(&str, u64)]) -> Result<u64> {
    let Some(&(first_label, first_ver)) = versions.first() else {
        return Ok(u64::from(SCHEMA_VERSION));
    };
    for &(label, ver) in &versions[1..] {
        if ver != first_ver {
            return Err(Error::new(
                Code::SchemaVersionMismatch,
                "",
                format!(
                    "{first_label} has schema_version {first_ver}, but {label} has schema_version {ver}"
                ),
            )
            .hint("migrate both projects to the same schema_version before comparing or merging"));
        }
    }
    Ok(first_ver)
}

fn unsupported_version(version: u64) -> Error {
    Error::new(
        Code::SchemaUnsupportedVersion,
        "",
        format!("the schema version is {version}, and this needs {SCHEMA_VERSION}"),
    )
}

fn output_exists(path: &Path) -> Error {
    Error::new(
        Code::ProjectExists,
        "/output",
        format!("there is already something at {}", path.display()),
    )
    .hint("choose another output path or pass --overwrite true")
}

fn list_asset_ids(project: &Path) -> BTreeSet<AssetId> {
    let mut ids = BTreeSet::new();
    let Ok(entries) = fs::read_dir(project.join(ASSETS_DIR)) else {
        return ids;
    };
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str() {
            if let Ok(id) = name.parse::<AssetId>() {
                ids.insert(id);
            }
        }
    }
    ids
}

fn scan_asset_hashes(val: &Value, out: &mut BTreeSet<AssetId>) {
    match val {
        Value::String(s) => {
            if s.len() == 64 {
                if let Ok(id) = s.parse::<AssetId>() {
                    out.insert(id);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                scan_asset_hashes(item, out);
            }
        }
        Value::Object(map) => {
            for v in map.values() {
                scan_asset_hashes(v, out);
            }
        }
        _ => {}
    }
}

fn collect_required_assets(
    merged: &Value,
    conflicts: &BTreeMap<String, MergeConflict>,
    sources: &[PathBuf],
) -> Result<BTreeMap<AssetId, PathBuf>> {
    // Explicit asset references that MUST exist in one of the source projects.
    let mut mandatory = BTreeSet::new();
    if let Some(meshes) = merged.get("mesh_assets").and_then(Value::as_object) {
        for entry in meshes.values() {
            if let Some(id) = entry
                .get("asset")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<AssetId>().ok())
            {
                mandatory.insert(id);
            }
        }
    }
    if let Some(images) = merged.get("images").and_then(Value::as_object) {
        for entry in images.values() {
            if let Some(id) = entry
                .get("asset")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<AssetId>().ok())
            {
                mandatory.insert(id);
            }
        }
    }
    if let Some(shape_keys) = merged.get("shape_keys").and_then(Value::as_object) {
        for mesh_keys in shape_keys.values() {
            if let Some(keys) = mesh_keys.get("keys").and_then(Value::as_object) {
                for key in keys.values() {
                    if let Some(id) = key
                        .get("asset")
                        .and_then(Value::as_str)
                        .and_then(|s| s.parse::<AssetId>().ok())
                    {
                        mandatory.insert(id);
                    }
                }
            }
        }
    }

    // Any 64-hex hash appearing in `merged` or `conflicts` that exists in a source `assets/` folder.
    let mut candidates = mandatory.clone();
    scan_asset_hashes(merged, &mut candidates);
    for conflict in conflicts.values() {
        scan_asset_hashes(&conflict.base, &mut candidates);
        scan_asset_hashes(&conflict.ours, &mut candidates);
        scan_asset_hashes(&conflict.theirs, &mut candidates);
    }

    let mut resolved = BTreeMap::new();
    for id in candidates {
        let name = id.to_string();
        let found = sources
            .iter()
            .map(|src| src.join(ASSETS_DIR).join(&name))
            .find(|p| p.metadata().is_ok_and(|m| m.is_file()));
        if let Some(path) = found {
            resolved.insert(id, path);
        } else if mandatory.contains(&id) {
            return Err(Error::new(
                Code::ProjectCorrupt,
                format!("/{ASSETS_DIR}/{id}"),
                format!("required asset {id} is absent from base, ours, and theirs"),
            ));
        }
    }
    Ok(resolved)
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn write_file_atomic(target: &Path, bytes: &[u8]) -> Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = parent_dir(target);
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.formora-{}-{seq}.tmp", std::process::id()));
    let written = (|| -> io::Result<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, target)
    })();
    if let Err(err) = written {
        let _ = fs::remove_file(&tmp);
        return Err(Error::new(
            Code::ProjectIo,
            "/output",
            format!("cannot write {}: {err}", target.display()),
        ));
    }
    Ok(())
}

fn write_project_folder(
    target: &Path,
    document_bytes: &[u8],
    assets: &BTreeMap<AssetId, PathBuf>,
    overwrite: bool,
) -> Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = parent_dir(target);
    if target.file_name().is_none() || !parent.is_dir() {
        return Err(Error::new(
            Code::ProjectIo,
            "/output",
            format!("parent folder {} does not exist", parent.display()),
        )
        .hint("create the parent folder first"));
    }
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.formora-{}-{seq}.tmp", std::process::id()));
    fs::create_dir(&tmp).map_err(|err| {
        Error::new(
            Code::ProjectIo,
            "/output",
            format!("cannot create temp folder {}: {err}", tmp.display()),
        )
    })?;

    let staged = (|| -> Result<()> {
        if !assets.is_empty() {
            let dst_assets = tmp.join(ASSETS_DIR);
            fs::create_dir(&dst_assets).map_err(|err| {
                Error::new(
                    Code::ProjectIo,
                    "/output",
                    format!("cannot create assets folder: {err}"),
                )
            })?;
            for (id, src_path) in assets {
                let bytes =
                    read_bounded(src_path, MAX_ASSET_BYTES, &format!("/{ASSETS_DIR}/{id}"))?;
                if AssetId::of(&bytes) != *id {
                    return Err(Error::new(
                        Code::ProjectCorrupt,
                        format!("/{ASSETS_DIR}/{id}"),
                        "asset content does not match its SHA-256 filename",
                    ));
                }
                let dst_path = dst_assets.join(id.to_string());
                let mut f = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&dst_path)
                    .map_err(|err| {
                        Error::new(
                            Code::ProjectIo,
                            format!("/{ASSETS_DIR}/{id}"),
                            format!("cannot write asset {id}: {err}"),
                        )
                    })?;
                f.write_all(&bytes)
                    .and_then(|()| f.sync_all())
                    .map_err(|err| {
                        Error::new(
                            Code::ProjectIo,
                            format!("/{ASSETS_DIR}/{id}"),
                            format!("cannot write asset {id}: {err}"),
                        )
                    })?;
            }
        }
        let doc_path = tmp.join(document::NAME);
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&doc_path)
            .map_err(|err| {
                Error::new(
                    Code::ProjectIo,
                    "/output",
                    format!("cannot write {}: {err}", doc_path.display()),
                )
            })?;
        f.write_all(document_bytes)
            .and_then(|()| f.sync_all())
            .map_err(|err| {
                Error::new(
                    Code::ProjectIo,
                    "/output",
                    format!("cannot write {}: {err}", doc_path.display()),
                )
            })?;
        Ok(())
    })();

    if let Err(err) = staged {
        let _ = fs::remove_dir_all(&tmp);
        return Err(err);
    }

    if overwrite && target.symlink_metadata().is_ok() {
        let backup = parent.join(format!(
            ".{name}.formora-old-{}-{seq}.tmp",
            std::process::id()
        ));
        fs::rename(target, &backup).map_err(|err| {
            let _ = fs::remove_dir_all(&tmp);
            Error::new(
                Code::ProjectIo,
                "/output",
                format!("cannot replace {}: {err}", target.display()),
            )
        })?;
        if let Err(err) = fs::rename(&tmp, target) {
            let _ = fs::rename(&backup, target);
            let _ = fs::remove_dir_all(&tmp);
            return Err(Error::new(
                Code::ProjectIo,
                "/output",
                format!(
                    "cannot move merged project into {}: {err}",
                    target.display()
                ),
            ));
        }
        let _ = fs::remove_dir_all(&backup);
    } else if let Err(err) = fs::rename(&tmp, target) {
        let _ = fs::remove_dir_all(&tmp);
        return Err(if target.symlink_metadata().is_ok() {
            output_exists(target)
        } else {
            Error::new(
                Code::ProjectIo,
                "/output",
                format!(
                    "cannot move merged project into {}: {err}",
                    target.display()
                ),
            )
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_and_merge_handle_escaping_and_symmetry() {
        let base = json!({
            "schema_version": 2,
            "revision": 1,
            "entities": {
                "a": {"name": "a", "parent": null, "transform": {"translation": [0.0, 0.0, 0.0]}}
            }
        });
        let mut ours = base.clone();
        ours["entities"]["a"]["transform"]["translation"] = json!([1.0, 0.0, 0.0]);
        let mut theirs = base.clone();
        theirs["entities"]["a"]["transform"]["translation"] = json!([2.0, 0.0, 0.0]);

        let entries = diff_documents(&base, &ours);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "/entities/a/transform/translation");

        let (m1, c1) = merge_documents(&base, &ours, &theirs);
        let (m2, c2) = merge_documents(&base, &theirs, &ours);
        assert_eq!(m1, m2);
        assert_eq!(c1.keys().collect::<Vec<_>>(), c2.keys().collect::<Vec<_>>());
        assert_eq!(c1.len(), 1);
        assert!(c1.contains_key("/entities/a/transform/translation"));
        assert_eq!(
            m1["entities"]["a"]["transform"]["translation"],
            json!([0.0, 0.0, 0.0])
        );
    }

    #[test]
    fn pointer_parser_handles_rfc6901_escapes() {
        assert_eq!(
            parse_json_pointer("/a~1b/c~0d").unwrap(),
            vec!["a/b", "c~d"]
        );
        assert!(parse_json_pointer("no-slash").is_err());
        assert!(parse_json_pointer("/bad~2escape").is_err());
    }
}
