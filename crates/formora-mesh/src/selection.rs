//! Conditional mesh element selection, combinators, topological walks, and reusable `--select`
//! resolution. See `docs/selection.md`.
use crate::queries::root;
use crate::tessellation;
use formora_core::error::{Code, Error, quoted};
use formora_core::json::pointer;
use formora_core::mesh::MeshHandle;
use formora_core::mesh::topology::{Domain, Edge, Element, Face, Mesh, Value as Attr, Vertex};
use formora_core::operation::{
    EditContext, Operation, RegistrationError, Registry, Result, Warning,
};
use formora_core::scene::{NamedSelection, Scene, SelectionDomain, check_new_id, unknown_mesh};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue, json};
use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, VecDeque};
use std::f64::consts::PI;

/// Maximum nesting depth of selector conditions (`all`, `any`, `not`, `linked.seed`).
pub const MAX_SELECTOR_DEPTH: usize = 8;

/// Default geometric tolerance in metres for `box`, `sphere`, and `halfspace`.
pub const DEFAULT_EPSILON: f64 = 1e-9;

/// Maximum absolute step count for `mesh.selection_grow`.
pub const MAX_GROW_STEPS: i32 = 10_000;

/// Small angular tolerance in degrees for normal and dihedral comparisons.
const ANGLE_EPS_DEGREES: f64 = 1e-12;

/// Minimum vector length before a direction or normal is treated as zero.
const ZERO_LEN_EPS: f64 = 1e-15;

/// Registers `mesh.select`, `mesh.selection_combine`, and `mesh.selection_grow`.
pub(crate) fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let topo_tri = json!({
        "mesh": "tri",
        "positions": [[0, 0, 0], [1, 0, 0], [0, 1, 0]],
        "faces": [[0, 1, 2]]
    });
    let saved_sel = json!({
        "mesh": "tri",
        "domain": "face",
        "where": {"sides": 3},
        "save_as": "all_tris"
    });
    for operation in [
        Operation::edit(
            "mesh.select",
            "Select mesh vertices, edges, or faces by condition and optionally save by name",
            select_op,
        )
        .example_after(
            [("mesh.create", topo_tri.clone())],
            json!({"mesh": "tri", "domain": "face", "where": {"sides": 3}}),
        ),
        Operation::edit(
            "mesh.selection_combine",
            "Combine two selections or invert one using union, intersection, difference, or invert",
            combine_op,
        )
        .example_after(
            [
                ("mesh.create", topo_tri.clone()),
                ("mesh.select", saved_sel.clone()),
            ],
            json!({"mesh": "tri", "a": "all_tris", "mode": "invert"}),
        ),
        Operation::edit(
            "mesh.selection_grow",
            "Expand, shrink, or collect connected elements from a selection",
            grow_op,
        )
        .example_after(
            [("mesh.create", topo_tri), ("mesh.select", saved_sel)],
            json!({"mesh": "tri", "selection": "all_tris", "mode": "grow", "steps": 1}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

// ---- Reusable `--select` API ----

/// Inline selector condition paired with its target element domain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InlineSelector {
    /// Element domain: `vertex`, `edge`, or `face`.
    pub domain: SelectionDomain,
    /// Selector condition JSON object (predicates and `all`/`any`/`not` combinators).
    #[serde(rename = "where")]
    pub condition: JsonValue,
}

/// Reusable input accepted by `--select` on editing operations: either a saved selection name
/// on the target mesh, or an inline `{ domain, where }` condition object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum SelectorInput {
    /// Name of a saved selection stored in `scene.mesh_selections[mesh]`.
    Name(String),
    /// Inline selector condition with explicit domain.
    Inline(InlineSelector),
}

/// Canonical result returned by [`resolve_selector`], always in mesh creation order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSelection {
    pub domain: SelectionDomain,
    pub ids: Vec<String>,
    pub empty: bool,
}

/// Resolves a [`SelectorInput`] against `mesh` and `scene`, returning live element IDs in
/// mesh creation order.
pub fn resolve_selector(
    scene: &Scene,
    mesh_id: &str,
    mesh: &Mesh,
    input: &SelectorInput,
    expected_domain: Option<SelectionDomain>,
    path: &str,
) -> Result<ResolvedSelection> {
    let (domain, ids) = match input {
        SelectorInput::Name(name) => {
            let saved = scene
                .mesh_selections
                .get(mesh_id)
                .and_then(|map| map.get(name))
                .ok_or_else(|| {
                    Error::new(
                        Code::MeshSelectionNotFound,
                        path,
                        format!(
                            "mesh {} has no saved selection {}",
                            quoted(mesh_id),
                            quoted(name)
                        ),
                    )
                })?;
            if let Some(expected) = expected_domain {
                if saved.domain != expected {
                    return Err(invalid_selector(
                        path,
                        format!(
                            "selection {} has domain {:?}, expected {:?}",
                            quoted(name),
                            saved.domain,
                            expected
                        ),
                    ));
                }
            }
            let live: BTreeSet<&str> = saved.ids.iter().map(String::as_str).collect();
            let ordered = all_domain_ids(mesh, saved.domain)
                .into_iter()
                .filter(|id| live.contains(id.as_str()))
                .collect();
            (saved.domain, ordered)
        }
        SelectorInput::Inline(inline) => {
            if let Some(expected) = expected_domain {
                if inline.domain != expected {
                    return Err(invalid_selector(
                        path,
                        format!(
                            "selector domain {:?} does not match expected domain {:?}",
                            inline.domain, expected
                        ),
                    ));
                }
            }
            let cond_path = format!("{path}/where");
            let mask = evaluate_condition(mesh, inline.domain, &inline.condition, 1, &cond_path)?;
            let ordered = ids_from_mask(mesh, inline.domain, &mask);
            (inline.domain, ordered)
        }
    };
    let empty = ids.is_empty();
    Ok(ResolvedSelection { domain, ids, empty })
}

// ---- Operations ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SelectInput {
    /// Mesh asset ID.
    mesh: String,
    /// Element domain to select: `vertex`, `edge`, or `face`.
    domain: SelectionDomain,
    /// Selector condition JSON object.
    #[serde(rename = "where")]
    condition: JsonValue,
    /// Optional name to save the resulting selection under on this mesh.
    save_as: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum CombineMode {
    Union,
    Intersection,
    Difference,
    Invert,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CombineInput {
    /// Mesh asset ID.
    mesh: String,
    /// First selection: saved selection name or inline `{ domain, where }`.
    a: SelectorInput,
    /// Second selection (required for union, intersection, difference; omit for invert).
    b: Option<SelectorInput>,
    /// Set operation: `union`, `intersection`, `difference`, or `invert`.
    mode: CombineMode,
    /// Optional name to save the resulting selection under on this mesh.
    save_as: Option<String>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum GrowMode {
    #[default]
    Grow,
    Shrink,
    Linked,
}

fn default_steps() -> i32 {
    1
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GrowInput {
    /// Mesh asset ID.
    mesh: String,
    /// Input selection: saved selection name or inline `{ domain, where }`.
    selection: SelectorInput,
    /// Operation mode: `grow` (default), `shrink`, or `linked`.
    #[serde(default)]
    mode: GrowMode,
    /// Number of steps in `-10000..=10000` (default 1). Negative shrinks when mode is `grow`.
    #[serde(default = "default_steps")]
    #[schemars(range(min = -10000, max = 10000))]
    steps: i32,
    /// Optional name to save the resulting selection under on this mesh.
    save_as: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct SelectionOutput {
    /// Mesh asset ID.
    mesh: String,
    /// Element domain of the returned IDs.
    domain: SelectionDomain,
    /// Number of selected elements.
    count: usize,
    /// Selected element IDs in mesh creation order.
    ids: Vec<String>,
    /// Saved selection name when `save_as` was provided.
    saved_as: Option<String>,
}

fn find_mesh<'a>(scene: &'a Scene, id: &str) -> Result<&'a MeshHandle> {
    scene
        .mesh_assets
        .get(id)
        .ok_or_else(|| unknown_mesh("/mesh", id))
}

fn finalize_selection(
    cx: &mut EditContext,
    mesh_id: String,
    domain: SelectionDomain,
    ids: Vec<String>,
    save_as: Option<String>,
) -> Result<SelectionOutput> {
    if let Some(name) = &save_as {
        check_new_id("/save_as", name)?;
        cx.scene_mut()
            .mesh_selections
            .entry(mesh_id.clone())
            .or_default()
            .insert(
                name.clone(),
                NamedSelection {
                    domain,
                    ids: ids.clone(),
                },
            );
    }
    if ids.is_empty() {
        cx.warn(Warning {
            code: Code::MeshSelectionEmpty,
            message: format!(
                "no {} elements matched selection on mesh {}",
                domain.as_str(),
                quoted(&mesh_id)
            ),
            path: pointer("/mesh_selections", &mesh_id),
        });
    }
    let count = ids.len();
    Ok(SelectionOutput {
        mesh: mesh_id,
        domain,
        count,
        ids,
        saved_as: save_as,
    })
}

fn select_op(cx: &mut EditContext, input: SelectInput) -> Result<SelectionOutput> {
    let (mesh, _) = find_mesh(cx.scene(), &input.mesh)?.topology()?;
    let mask = evaluate_condition(mesh, input.domain, &input.condition, 1, "/where")?;
    let ids = ids_from_mask(mesh, input.domain, &mask);
    finalize_selection(cx, input.mesh, input.domain, ids, input.save_as)
}

fn combine_op(cx: &mut EditContext, input: CombineInput) -> Result<SelectionOutput> {
    let (mesh, _) = find_mesh(cx.scene(), &input.mesh)?.topology()?;
    let a = resolve_selector(cx.scene(), &input.mesh, mesh, &input.a, None, "/a")?;
    let all_ids = all_domain_ids(mesh, a.domain);
    let set_a: BTreeSet<&str> = a.ids.iter().map(String::as_str).collect();
    let ids = match input.mode {
        CombineMode::Invert => {
            if input.b.is_some() {
                return Err(invalid_selector("/b", "b must be omitted for invert mode"));
            }
            all_ids
                .into_iter()
                .filter(|id| !set_a.contains(id.as_str()))
                .collect()
        }
        mode => {
            let b_input = input.b.as_ref().ok_or_else(|| {
                invalid_selector(
                    "/b",
                    "b is required for union, intersection, and difference",
                )
            })?;
            let b = resolve_selector(cx.scene(), &input.mesh, mesh, b_input, Some(a.domain), "/b")?;
            let set_b: BTreeSet<&str> = b.ids.iter().map(String::as_str).collect();
            all_ids
                .into_iter()
                .filter(|id| match mode {
                    CombineMode::Union => {
                        set_a.contains(id.as_str()) || set_b.contains(id.as_str())
                    }
                    CombineMode::Intersection => {
                        set_a.contains(id.as_str()) && set_b.contains(id.as_str())
                    }
                    CombineMode::Difference => {
                        set_a.contains(id.as_str()) && !set_b.contains(id.as_str())
                    }
                    CombineMode::Invert => unreachable!(),
                })
                .collect()
        }
    };
    finalize_selection(cx, input.mesh, a.domain, ids, input.save_as)
}

fn grow_op(cx: &mut EditContext, input: GrowInput) -> Result<SelectionOutput> {
    if !(-MAX_GROW_STEPS..=MAX_GROW_STEPS).contains(&input.steps) {
        return Err(invalid_selector(
            "/steps",
            format!("steps must be between -{MAX_GROW_STEPS} and {MAX_GROW_STEPS}"),
        ));
    }
    let (mesh, _) = find_mesh(cx.scene(), &input.mesh)?.topology()?;
    let resolved = resolve_selector(
        cx.scene(),
        &input.mesh,
        mesh,
        &input.selection,
        None,
        "/selection",
    )?;
    let all_ids = all_domain_ids(mesh, resolved.domain);
    let selected_set: BTreeSet<&str> = resolved.ids.iter().map(String::as_str).collect();
    let mut mask: Vec<bool> = all_ids
        .iter()
        .map(|id| selected_set.contains(id.as_str()))
        .collect();
    let adj = build_adjacency(mesh, resolved.domain);
    match input.mode {
        GrowMode::Linked => {
            mask = flood_fill(&adj, &mask);
        }
        GrowMode::Grow if input.steps >= 0 => {
            mask = step_grow(&adj, mask, input.steps as usize);
        }
        GrowMode::Grow => {
            mask = step_shrink(&adj, mask, input.steps.unsigned_abs() as usize);
        }
        GrowMode::Shrink => {
            mask = step_shrink(&adj, mask, input.steps.unsigned_abs() as usize);
        }
    }
    let ids = all_ids
        .into_iter()
        .enumerate()
        .filter_map(|(i, id)| mask[i].then_some(id))
        .collect();
    finalize_selection(cx, input.mesh, resolved.domain, ids, input.save_as)
}

// ---- Condition evaluator ----

fn invalid_selector(path: &str, message: impl Into<String>) -> Error {
    Error::new(Code::MeshInvalidSelector, path, message)
}

fn require_domain(
    actual: SelectionDomain,
    allowed: &[SelectionDomain],
    predicate: &str,
    path: &str,
) -> Result<()> {
    if allowed.contains(&actual) {
        Ok(())
    } else {
        let names: Vec<&str> = allowed.iter().map(|d| d.as_str()).collect();
        Err(invalid_selector(
            path,
            format!(
                "predicate {:?} applies to {} domain, not {}",
                predicate,
                names.join(" or "),
                actual.as_str()
            ),
        ))
    }
}

fn check_allowed_keys(obj: &Map<String, JsonValue>, allowed: &[&str], path: &str) -> Result<()> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(invalid_selector(
                &pointer(path, key),
                format!("unknown field {}", quoted(key)),
            ));
        }
    }
    Ok(())
}

fn as_object<'a>(
    value: &'a JsonValue,
    path: &str,
    what: &str,
) -> Result<&'a Map<String, JsonValue>> {
    value
        .as_object()
        .ok_or_else(|| invalid_selector(path, format!("expected {what} object")))
}

fn as_finite_f64(value: &JsonValue, path: &str, what: &str) -> Result<f64> {
    let n = value
        .as_f64()
        .ok_or_else(|| invalid_selector(path, format!("expected finite number for {what}")))?;
    if !n.is_finite() {
        return Err(invalid_selector(path, format!("{what} must be finite")));
    }
    Ok(n)
}

fn as_vec3(value: &JsonValue, path: &str, what: &str) -> Result<[f64; 3]> {
    let arr = value
        .as_array()
        .filter(|a| a.len() == 3)
        .ok_or_else(|| invalid_selector(path, format!("expected {what} as [x, y, z]")))?;
    Ok([
        as_finite_f64(&arr[0], &format!("{path}/0"), what)?,
        as_finite_f64(&arr[1], &format!("{path}/1"), what)?,
        as_finite_f64(&arr[2], &format!("{path}/2"), what)?,
    ])
}

fn parse_epsilon(obj: &Map<String, JsonValue>, path: &str) -> Result<f64> {
    match obj.get("epsilon") {
        None => Ok(DEFAULT_EPSILON),
        Some(v) => {
            let eps = as_finite_f64(v, &format!("{path}/epsilon"), "epsilon")?;
            if eps < 0.0 {
                return Err(invalid_selector(
                    &format!("{path}/epsilon"),
                    "epsilon must be non-negative",
                ));
            }
            Ok(eps)
        }
    }
}

fn parse_usize_range(
    value: &JsonValue,
    path: &str,
    allow_shorthand: bool,
) -> Result<(Option<usize>, Option<usize>)> {
    if allow_shorthand {
        if let Some(n) = value.as_u64() {
            let n =
                usize::try_from(n).map_err(|_| invalid_selector(path, "integer out of range"))?;
            return Ok((Some(n), Some(n)));
        }
    }
    let obj = as_object(value, path, "range")?;
    if allow_shorthand {
        check_allowed_keys(obj, &["count", "min", "max"], path)?;
        if let Some(c) = obj.get("count") {
            if obj.contains_key("min") || obj.contains_key("max") {
                return Err(invalid_selector(
                    path,
                    "give either count or min/max, not both",
                ));
            }
            let c = c.as_u64().ok_or_else(|| {
                invalid_selector(&format!("{path}/count"), "expected non-negative integer")
            })?;
            let c =
                usize::try_from(c).map_err(|_| invalid_selector(path, "integer out of range"))?;
            return Ok((Some(c), Some(c)));
        }
    } else {
        check_allowed_keys(obj, &["min", "max"], path)?;
    }
    let min = match obj.get("min") {
        Some(v) => Some(
            usize::try_from(v.as_u64().ok_or_else(|| {
                invalid_selector(&format!("{path}/min"), "expected non-negative integer")
            })?)
            .map_err(|_| invalid_selector(&format!("{path}/min"), "integer out of range"))?,
        ),
        None => None,
    };
    let max = match obj.get("max") {
        Some(v) => Some(
            usize::try_from(v.as_u64().ok_or_else(|| {
                invalid_selector(&format!("{path}/max"), "expected non-negative integer")
            })?)
            .map_err(|_| invalid_selector(&format!("{path}/max"), "integer out of range"))?,
        ),
        None => None,
    };
    if min.is_none() && max.is_none() {
        return Err(invalid_selector(path, "give at least one of min or max"));
    }
    if let (Some(lo), Some(hi)) = (min, max) {
        if lo > hi {
            return Err(invalid_selector(path, "min must be <= max"));
        }
    }
    Ok((min, max))
}

fn parse_f64_range(value: &JsonValue, path: &str) -> Result<(Option<f64>, Option<f64>)> {
    let obj = as_object(value, path, "range")?;
    check_allowed_keys(obj, &["min", "max"], path)?;
    let min = match obj.get("min") {
        Some(v) => {
            let n = as_finite_f64(v, &format!("{path}/min"), "min")?;
            if n < 0.0 {
                return Err(invalid_selector(
                    &format!("{path}/min"),
                    "min must be non-negative",
                ));
            }
            Some(n)
        }
        None => None,
    };
    let max = match obj.get("max") {
        Some(v) => {
            let n = as_finite_f64(v, &format!("{path}/max"), "max")?;
            if n < 0.0 {
                return Err(invalid_selector(
                    &format!("{path}/max"),
                    "max must be non-negative",
                ));
            }
            Some(n)
        }
        None => None,
    };
    if min.is_none() && max.is_none() {
        return Err(invalid_selector(path, "give at least one of min or max"));
    }
    if let (Some(lo), Some(hi)) = (min, max) {
        if lo > hi {
            return Err(invalid_selector(path, "min must be <= max"));
        }
    }
    Ok((min, max))
}

fn parse_angle_degrees(value: &JsonValue, path: &str) -> Result<f64> {
    let deg = as_finite_f64(value, path, "angle_degrees")?;
    if !(0.0..=180.0).contains(&deg) {
        return Err(invalid_selector(
            path,
            "angle_degrees must be between 0 and 180",
        ));
    }
    Ok(deg)
}

fn evaluate_condition(
    mesh: &Mesh,
    domain: SelectionDomain,
    condition: &JsonValue,
    depth: usize,
    path: &str,
) -> Result<Vec<bool>> {
    if depth > MAX_SELECTOR_DEPTH {
        return Err(invalid_selector(
            path,
            format!("selector nesting exceeds maximum depth {MAX_SELECTOR_DEPTH}"),
        ));
    }
    let obj = as_object(condition, path, "selector condition")?;
    if obj.len() != 1 {
        return Err(invalid_selector(
            path,
            "a selector condition object must have exactly one key",
        ));
    }
    let (key, val) = obj.iter().next().expect("len == 1");
    let key_path = pointer(path, key);
    let n = mesh.count(domain.to_topology_domain());

    match key.as_str() {
        "all" => {
            let items = val
                .as_array()
                .ok_or_else(|| invalid_selector(&key_path, "expected array of conditions"))?;
            let mut acc = vec![true; n];
            for (i, item) in items.iter().enumerate() {
                let child =
                    evaluate_condition(mesh, domain, item, depth + 1, &format!("{key_path}/{i}"))?;
                for (a, c) in acc.iter_mut().zip(child) {
                    *a &= c;
                }
            }
            Ok(acc)
        }
        "any" => {
            let items = val
                .as_array()
                .ok_or_else(|| invalid_selector(&key_path, "expected array of conditions"))?;
            let mut acc = vec![false; n];
            for (i, item) in items.iter().enumerate() {
                let child =
                    evaluate_condition(mesh, domain, item, depth + 1, &format!("{key_path}/{i}"))?;
                for (a, c) in acc.iter_mut().zip(child) {
                    *a |= c;
                }
            }
            Ok(acc)
        }
        "not" => {
            let child = evaluate_condition(mesh, domain, val, depth + 1, &key_path)?;
            Ok(child.into_iter().map(|b| !b).collect())
        }
        "ids" => eval_ids(mesh, domain, val, &key_path),
        "index" => {
            let (min, max) = parse_usize_range(val, &key_path, false)?;
            Ok((0..n)
                .map(|i| min.is_none_or(|lo| i >= lo) && max.is_none_or(|hi| i <= hi))
                .collect())
        }
        "normal" => eval_normal(mesh, domain, val, &key_path),
        "box" => eval_box(mesh, domain, val, &key_path),
        "sphere" => eval_sphere(mesh, domain, val, &key_path),
        "halfspace" => eval_halfspace(mesh, domain, val, &key_path),
        "area" => eval_area(mesh, domain, val, &key_path),
        "length" => eval_length(mesh, domain, val, &key_path),
        "valence" => eval_valence(mesh, domain, val, &key_path),
        "sides" => eval_sides(mesh, domain, val, &key_path),
        "boundary" => eval_boundary(mesh, domain, val, &key_path),
        "non_manifold" => eval_non_manifold(mesh, domain, val, &key_path),
        "sharp" => eval_sharp(mesh, domain, val, &key_path),
        "material" => eval_material(mesh, domain, val, &key_path),
        "attribute" => eval_attribute(mesh, domain, val, &key_path),
        "linked" => eval_linked(mesh, domain, val, depth, &key_path),
        "edge_loop" => eval_edge_loop(mesh, domain, val, &key_path),
        "edge_ring" => eval_edge_ring(mesh, domain, val, &key_path),
        "shortest_path" => eval_shortest_path(mesh, domain, val, &key_path),
        "random" => eval_random(n, val, &key_path),
        other => Err(invalid_selector(
            &key_path,
            format!("unknown selector predicate {}", quoted(other)),
        )),
    }
}

// ---- Individual predicates ----

fn eval_ids(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    path: &str,
) -> Result<Vec<bool>> {
    let arr = val
        .as_array()
        .ok_or_else(|| invalid_selector(path, "expected array of element IDs"))?;
    let mut wanted = BTreeSet::new();
    for (i, item) in arr.iter().enumerate() {
        let id = item.as_str().filter(|s| !s.is_empty()).ok_or_else(|| {
            invalid_selector(&format!("{path}/{i}"), "expected non-empty ID string")
        })?;
        wanted.insert(id);
    }
    Ok(all_domain_ids(mesh, domain)
        .into_iter()
        .map(|id| wanted.contains(id.as_str()))
        .collect())
}

fn eval_normal(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    path: &str,
) -> Result<Vec<bool>> {
    require_domain(
        domain,
        &[SelectionDomain::Vertex, SelectionDomain::Face],
        "normal",
        path,
    )?;
    let obj = as_object(val, path, "normal predicate")?;
    check_allowed_keys(obj, &["direction", "angle_degrees"], path)?;
    let dir_raw = obj
        .get("direction")
        .ok_or_else(|| invalid_selector(&format!("{path}/direction"), "direction is required"))?;
    let dir = vec3_normalize(as_vec3(dir_raw, &format!("{path}/direction"), "direction")?)
        .ok_or_else(|| {
            invalid_selector(&format!("{path}/direction"), "direction must be non-zero")
        })?;
    let angle_raw = obj.get("angle_degrees").ok_or_else(|| {
        invalid_selector(
            &format!("{path}/angle_degrees"),
            "angle_degrees is required",
        )
    })?;
    let max_angle = parse_angle_degrees(angle_raw, &format!("{path}/angle_degrees"))?;

    let matches = |n: Option<[f64; 3]>| match n {
        Some(normal) => angle_between_degrees(normal, dir) <= max_angle + ANGLE_EPS_DEGREES,
        None => false,
    };
    Ok(match domain {
        SelectionDomain::Face => mesh
            .faces()
            .map(|f| matches(face_unit_normal(mesh, f)))
            .collect(),
        SelectionDomain::Vertex => mesh
            .vertices()
            .map(|v| matches(vertex_unit_normal(mesh, v)))
            .collect(),
        SelectionDomain::Edge => unreachable!(),
    })
}

fn eval_box(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    path: &str,
) -> Result<Vec<bool>> {
    let obj = as_object(val, path, "box predicate")?;
    check_allowed_keys(obj, &["min", "max", "epsilon"], path)?;
    let min = as_vec3(
        obj.get("min")
            .ok_or_else(|| invalid_selector(&format!("{path}/min"), "min is required"))?,
        &format!("{path}/min"),
        "min",
    )?;
    let max = as_vec3(
        obj.get("max")
            .ok_or_else(|| invalid_selector(&format!("{path}/max"), "max is required"))?,
        &format!("{path}/max"),
        "max",
    )?;
    for k in 0..3 {
        if min[k] > max[k] {
            return Err(invalid_selector(
                path,
                "box min must be <= max on every axis",
            ));
        }
    }
    let eps = parse_epsilon(obj, path)?;
    let inside = |p: [f64; 3]| (0..3).all(|k| p[k] >= min[k] - eps && p[k] <= max[k] + eps);
    Ok(eval_vertex_test(mesh, domain, inside))
}

fn eval_sphere(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    path: &str,
) -> Result<Vec<bool>> {
    let obj = as_object(val, path, "sphere predicate")?;
    check_allowed_keys(obj, &["center", "radius", "epsilon"], path)?;
    let center = as_vec3(
        obj.get("center")
            .ok_or_else(|| invalid_selector(&format!("{path}/center"), "center is required"))?,
        &format!("{path}/center"),
        "center",
    )?;
    let radius = as_finite_f64(
        obj.get("radius")
            .ok_or_else(|| invalid_selector(&format!("{path}/radius"), "radius is required"))?,
        &format!("{path}/radius"),
        "radius",
    )?;
    if radius < 0.0 {
        return Err(invalid_selector(
            &format!("{path}/radius"),
            "radius must be non-negative",
        ));
    }
    let eps = parse_epsilon(obj, path)?;
    let limit = radius + eps;
    let inside = |p: [f64; 3]| vec3_len(vec3_sub(p, center)) <= limit;
    Ok(eval_vertex_test(mesh, domain, inside))
}

fn eval_halfspace(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    path: &str,
) -> Result<Vec<bool>> {
    let obj = as_object(val, path, "halfspace predicate")?;
    check_allowed_keys(obj, &["point", "normal", "epsilon"], path)?;
    let point = match obj.get("point") {
        Some(v) => as_vec3(v, &format!("{path}/point"), "point")?,
        None => [0.0, 0.0, 0.0],
    };
    let normal_raw = obj
        .get("normal")
        .ok_or_else(|| invalid_selector(&format!("{path}/normal"), "normal is required"))?;
    let normal = vec3_normalize(as_vec3(normal_raw, &format!("{path}/normal"), "normal")?)
        .ok_or_else(|| invalid_selector(&format!("{path}/normal"), "normal must be non-zero"))?;
    let eps = parse_epsilon(obj, path)?;
    let inside = |p: [f64; 3]| vec3_dot(vec3_sub(p, point), normal) >= -eps;
    Ok(eval_vertex_test(mesh, domain, inside))
}

fn eval_vertex_test(
    mesh: &Mesh,
    domain: SelectionDomain,
    test: impl Fn([f64; 3]) -> bool,
) -> Vec<bool> {
    match domain {
        SelectionDomain::Vertex => mesh.vertices().map(|v| test(mesh.position(v))).collect(),
        SelectionDomain::Edge => mesh
            .edges()
            .map(|e| {
                mesh.edge_vertices(e)
                    .iter()
                    .all(|v| test(mesh.position(*v)))
            })
            .collect(),
        SelectionDomain::Face => mesh
            .faces()
            .map(|f| {
                mesh.face_corners(f)
                    .all(|c| test(mesh.position(mesh.corner_vertex(c))))
            })
            .collect(),
    }
}

fn eval_area(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    path: &str,
) -> Result<Vec<bool>> {
    require_domain(domain, &[SelectionDomain::Face], "area", path)?;
    let (min, max) = parse_f64_range(val, path)?;
    Ok(mesh
        .faces()
        .map(|f| {
            let area = face_area(mesh, f);
            min.is_none_or(|lo| area >= lo) && max.is_none_or(|hi| area <= hi)
        })
        .collect())
}

fn eval_length(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    path: &str,
) -> Result<Vec<bool>> {
    require_domain(domain, &[SelectionDomain::Edge], "length", path)?;
    let (min, max) = parse_f64_range(val, path)?;
    Ok(mesh
        .edges()
        .map(|e| {
            let [a, b] = mesh.edge_vertices(e);
            let len = vec3_len(vec3_sub(mesh.position(b), mesh.position(a)));
            min.is_none_or(|lo| len >= lo) && max.is_none_or(|hi| len <= hi)
        })
        .collect())
}

fn eval_valence(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    path: &str,
) -> Result<Vec<bool>> {
    let (min, max) = parse_usize_range(val, path, true)?;
    let in_range = |v: usize| min.is_none_or(|lo| v >= lo) && max.is_none_or(|hi| v <= hi);
    Ok(match domain {
        SelectionDomain::Vertex => mesh
            .vertices()
            .map(|v| in_range(mesh.vertex_edges(v).len()))
            .collect(),
        SelectionDomain::Edge => mesh
            .edges()
            .map(|e| in_range(mesh.edge_faces(e).len()))
            .collect(),
        SelectionDomain::Face => {
            let adj = build_adjacency(mesh, SelectionDomain::Face);
            adj.into_iter().map(|nbrs| in_range(nbrs.len())).collect()
        }
    })
}

fn eval_sides(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    path: &str,
) -> Result<Vec<bool>> {
    require_domain(domain, &[SelectionDomain::Face], "sides", path)?;
    let (min, max) = parse_usize_range(val, path, true)?;
    Ok(mesh
        .faces()
        .map(|f| {
            let count = mesh.face_corners(f).count();
            min.is_none_or(|lo| count >= lo) && max.is_none_or(|hi| count <= hi)
        })
        .collect())
}

fn eval_boundary(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    path: &str,
) -> Result<Vec<bool>> {
    let wanted = val
        .as_bool()
        .ok_or_else(|| invalid_selector(path, "expected boolean"))?;
    Ok(match domain {
        SelectionDomain::Edge => mesh
            .edges()
            .map(|e| is_edge_boundary(mesh, e) == wanted)
            .collect(),
        SelectionDomain::Vertex => mesh
            .vertices()
            .map(|v| {
                mesh.vertex_edges(v)
                    .into_iter()
                    .any(|e| is_edge_boundary(mesh, e))
                    == wanted
            })
            .collect(),
        SelectionDomain::Face => mesh
            .faces()
            .map(|f| {
                mesh.face_corners(f)
                    .any(|c| is_edge_boundary(mesh, mesh.corner_edge(c)))
                    == wanted
            })
            .collect(),
    })
}

fn eval_non_manifold(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    path: &str,
) -> Result<Vec<bool>> {
    let wanted = val
        .as_bool()
        .ok_or_else(|| invalid_selector(path, "expected boolean"))?;
    Ok(match domain {
        SelectionDomain::Edge => mesh
            .edges()
            .map(|e| is_edge_non_manifold(mesh, e) == wanted)
            .collect(),
        SelectionDomain::Vertex => mesh
            .vertices()
            .map(|v| is_vertex_non_manifold(mesh, v) == wanted)
            .collect(),
        SelectionDomain::Face => mesh
            .faces()
            .map(|f| {
                mesh.face_corners(f)
                    .any(|c| is_edge_non_manifold(mesh, mesh.corner_edge(c)))
                    == wanted
            })
            .collect(),
    })
}

fn eval_sharp(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    path: &str,
) -> Result<Vec<bool>> {
    require_domain(domain, &[SelectionDomain::Edge], "sharp", path)?;
    let obj = as_object(val, path, "sharp predicate")?;
    check_allowed_keys(obj, &["angle_degrees"], path)?;
    let angle_raw = obj.get("angle_degrees").ok_or_else(|| {
        invalid_selector(
            &format!("{path}/angle_degrees"),
            "angle_degrees is required",
        )
    })?;
    let threshold = parse_angle_degrees(angle_raw, &format!("{path}/angle_degrees"))?;

    Ok(mesh
        .edges()
        .map(|e| {
            let corners = mesh.edge_corners(e);
            if corners.len() != 2
                || mesh.corner_vertex(corners[0]) == mesh.corner_vertex(corners[1])
            {
                return false;
            }
            let fa = mesh.corner_face(corners[0]);
            let fb = mesh.corner_face(corners[1]);
            if fa == fb {
                return false;
            }
            let (Some(na), Some(nb)) = (face_unit_normal(mesh, fa), face_unit_normal(mesh, fb))
            else {
                return false;
            };
            angle_between_degrees(na, nb) >= threshold - ANGLE_EPS_DEGREES
        })
        .collect())
}

fn eval_material(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    path: &str,
) -> Result<Vec<bool>> {
    require_domain(domain, &[SelectionDomain::Face], "material", path)?;
    let target_slot: i64 = match val {
        JsonValue::Null => -1,
        JsonValue::Number(n) => {
            let s = n.as_i64().ok_or_else(|| {
                invalid_selector(path, "material slot must be an integer or null")
            })?;
            if s < -1 {
                return Err(invalid_selector(
                    path,
                    "material slot must be >= -1 or null",
                ));
            }
            s
        }
        JsonValue::Object(obj) => {
            check_allowed_keys(obj, &["slot"], path)?;
            let slot_val = obj
                .get("slot")
                .ok_or_else(|| invalid_selector(&format!("{path}/slot"), "slot is required"))?;
            match slot_val {
                JsonValue::Null => -1,
                JsonValue::Number(n) => {
                    let s = n.as_i64().ok_or_else(|| {
                        invalid_selector(&format!("{path}/slot"), "slot must be an integer or null")
                    })?;
                    if s < -1 {
                        return Err(invalid_selector(
                            &format!("{path}/slot"),
                            "slot must be >= -1 or null",
                        ));
                    }
                    s
                }
                _ => {
                    return Err(invalid_selector(
                        &format!("{path}/slot"),
                        "expected integer or null",
                    ));
                }
            }
        }
        _ => {
            return Err(invalid_selector(
                path,
                "expected material slot integer, null, or { slot }",
            ));
        }
    };

    let has_layer = mesh
        .layers()
        .iter()
        .any(|l| l.name == "material_slot" && l.domain == Domain::Face);
    if !has_layer {
        return Ok(vec![target_slot == -1; mesh.count(Domain::Face)]);
    }
    Ok(mesh
        .faces()
        .map(|f| match mesh.value("material_slot", f) {
            Ok(Attr::I64(slot)) => slot == target_slot,
            _ => false,
        })
        .collect())
}

fn eval_attribute(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    path: &str,
) -> Result<Vec<bool>> {
    let obj = as_object(val, path, "attribute predicate")?;
    check_allowed_keys(obj, &["name", "op", "value"], path)?;
    let name = obj
        .get("name")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid_selector(&format!("{path}/name"), "attribute name is required"))?;
    let op = obj
        .get("op")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| invalid_selector(&format!("{path}/op"), "comparison op is required"))?;
    if !matches!(op, "eq" | "ne" | "lt" | "le" | "gt" | "ge") {
        return Err(invalid_selector(
            &format!("{path}/op"),
            format!("unknown comparison op {}", quoted(op)),
        ));
    }
    let raw_target = obj
        .get("value")
        .ok_or_else(|| invalid_selector(&format!("{path}/value"), "value is required"))?;
    let layer = mesh
        .layers()
        .into_iter()
        .find(|l| l.name == name)
        .ok_or_else(|| {
            invalid_selector(
                &format!("{path}/name"),
                format!("no attribute layer {}", quoted(name)),
            )
        })?;
    if layer.domain != domain.to_topology_domain() {
        return Err(invalid_selector(
            &format!("{path}/name"),
            format!(
                "layer {} belongs to {:?}, not {}",
                quoted(name),
                layer.domain,
                domain.as_str()
            ),
        ));
    }

    use formora_core::mesh::topology::AttributeType;
    let target =
        match layer.kind {
            AttributeType::Bool => {
                if !matches!(op, "eq" | "ne") {
                    return Err(invalid_selector(
                        &format!("{path}/op"),
                        "bool attribute supports only eq and ne",
                    ));
                }
                Attr::Bool(raw_target.as_bool().ok_or_else(|| {
                    invalid_selector(&format!("{path}/value"), "expected boolean")
                })?)
            }
            AttributeType::I64 => {
                Attr::I64(raw_target.as_i64().ok_or_else(|| {
                    invalid_selector(&format!("{path}/value"), "expected integer")
                })?)
            }
            AttributeType::F64 => Attr::F64(as_finite_f64(
                raw_target,
                &format!("{path}/value"),
                "value",
            )?),
            AttributeType::String => Attr::String(
                raw_target
                    .as_str()
                    .ok_or_else(|| invalid_selector(&format!("{path}/value"), "expected string"))?
                    .to_owned(),
            ),
            AttributeType::Vec2 => {
                if !matches!(op, "eq" | "ne") {
                    return Err(invalid_selector(
                        &format!("{path}/op"),
                        "vector attribute supports only eq and ne",
                    ));
                }
                Attr::Vec2(parse_fixed_vec(raw_target, &format!("{path}/value"))?)
            }
            AttributeType::Vec3 => {
                if !matches!(op, "eq" | "ne") {
                    return Err(invalid_selector(
                        &format!("{path}/op"),
                        "vector attribute supports only eq and ne",
                    ));
                }
                Attr::Vec3(parse_fixed_vec(raw_target, &format!("{path}/value"))?)
            }
            AttributeType::Vec4 => {
                if !matches!(op, "eq" | "ne") {
                    return Err(invalid_selector(
                        &format!("{path}/op"),
                        "vector attribute supports only eq and ne",
                    ));
                }
                Attr::Vec4(parse_fixed_vec(raw_target, &format!("{path}/value"))?)
            }
        };

    let elements: Vec<Element> = match domain {
        SelectionDomain::Vertex => mesh.vertices().map(Element::from).collect(),
        SelectionDomain::Edge => mesh.edges().map(Element::from).collect(),
        SelectionDomain::Face => mesh.faces().map(Element::from).collect(),
    };
    Ok(elements
        .into_iter()
        .map(|el| match mesh.value(name, el) {
            Ok(v) => compare_attr(&v, op, &target),
            Err(_) => false,
        })
        .collect())
}

fn parse_fixed_vec<const N: usize>(value: &JsonValue, path: &str) -> Result<[f64; N]> {
    let arr = value
        .as_array()
        .filter(|a| a.len() == N)
        .ok_or_else(|| invalid_selector(path, format!("expected array of {N} finite numbers")))?;
    let mut out = [0.0; N];
    for (i, item) in arr.iter().enumerate() {
        out[i] = as_finite_f64(item, &format!("{path}/{i}"), "vector component")?;
    }
    Ok(out)
}

fn compare_attr(lhs: &Attr, op: &str, rhs: &Attr) -> bool {
    match (lhs, rhs) {
        (Attr::Bool(a), Attr::Bool(b)) => match op {
            "eq" => a == b,
            "ne" => a != b,
            _ => false,
        },
        (Attr::I64(a), Attr::I64(b)) => cmp_ord(a.cmp(b), op),
        (Attr::F64(a), Attr::F64(b)) => cmp_ord(a.total_cmp(b), op),
        (Attr::String(a), Attr::String(b)) => cmp_ord(a.as_bytes().cmp(b.as_bytes()), op),
        (Attr::Vec2(a), Attr::Vec2(b)) => match op {
            "eq" => a == b,
            "ne" => a != b,
            _ => false,
        },
        (Attr::Vec3(a), Attr::Vec3(b)) => match op {
            "eq" => a == b,
            "ne" => a != b,
            _ => false,
        },
        (Attr::Vec4(a), Attr::Vec4(b)) => match op {
            "eq" => a == b,
            "ne" => a != b,
            _ => false,
        },
        _ => false,
    }
}

fn cmp_ord(ord: std::cmp::Ordering, op: &str) -> bool {
    match op {
        "eq" => ord.is_eq(),
        "ne" => ord.is_ne(),
        "lt" => ord.is_lt(),
        "le" => ord.is_le(),
        "gt" => ord.is_gt(),
        "ge" => ord.is_ge(),
        _ => false,
    }
}

fn eval_linked(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    depth: usize,
    path: &str,
) -> Result<Vec<bool>> {
    let obj = as_object(val, path, "linked predicate")?;
    check_allowed_keys(obj, &["ids", "seed"], path)?;
    let seed_mask = match (obj.get("ids"), obj.get("seed")) {
        (Some(ids), None) => eval_ids(mesh, domain, ids, &format!("{path}/ids"))?,
        (None, Some(seed)) => {
            evaluate_condition(mesh, domain, seed, depth + 1, &format!("{path}/seed"))?
        }
        _ => {
            return Err(invalid_selector(
                path,
                "linked requires exactly one of ids or seed",
            ));
        }
    };
    let adj = build_adjacency(mesh, domain);
    Ok(flood_fill(&adj, &seed_mask))
}

fn parse_single_id_arg(val: &JsonValue, key: &str, path: &str) -> Result<String> {
    if let Some(s) = val.as_str() {
        if s.is_empty() {
            return Err(invalid_selector(path, format!("{key} must not be empty")));
        }
        return Ok(s.to_owned());
    }
    let obj = as_object(val, path, "predicate")?;
    check_allowed_keys(obj, &[key], path)?;
    let s = obj
        .get(key)
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid_selector(&pointer(path, key), format!("{key} is required")))?;
    Ok(s.to_owned())
}

fn eval_edge_loop(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    path: &str,
) -> Result<Vec<bool>> {
    require_domain(domain, &[SelectionDomain::Edge], "edge_loop", path)?;
    let start_id = parse_single_id_arg(val, "edge", path)?;
    let start_edge = mesh
        .edge(&start_id)
        .map_err(|_| invalid_selector(path, format!("mesh has no edge {}", quoted(&start_id))))?;

    let edges: Vec<Edge> = mesh.edges().collect();
    let mut visited = vec![false; mesh.places(Domain::Edge)];
    visited[start_edge.index()] = true;

    for end in mesh.edge_vertices(start_edge) {
        let mut cur_edge = start_edge;
        let mut cur_vertex = end;
        while let Some(next_edge) = next_loop_edge(mesh, cur_edge, cur_vertex) {
            if visited[next_edge.index()] {
                break;
            }
            visited[next_edge.index()] = true;
            let [u, v] = mesh.edge_vertices(next_edge);
            cur_vertex = if u == cur_vertex { v } else { u };
            cur_edge = next_edge;
        }
    }

    Ok(edges.into_iter().map(|e| visited[e.index()]).collect())
}

fn next_loop_edge(mesh: &Mesh, cur_edge: Edge, vertex: Vertex) -> Option<Edge> {
    let inc_edges = mesh.vertex_edges(vertex);
    let mut inc_faces = BTreeSet::new();
    for &e in &inc_edges {
        for f in mesh.edge_faces(e) {
            inc_faces.insert(f);
        }
    }
    let cur_faces: BTreeSet<Face> = mesh.edge_faces(cur_edge).into_iter().collect();
    let is_interior_quad = inc_edges.len() == 4 && inc_faces.len() == 4;
    let is_boundary_quad =
        inc_edges.len() == 3 && inc_faces.len() == 2 && is_edge_boundary(mesh, cur_edge);
    if !is_interior_quad && !is_boundary_quad {
        return None;
    }
    let mut candidates = inc_edges.into_iter().filter(|&e| {
        if e == cur_edge {
            return false;
        }
        let faces = mesh.edge_faces(e);
        faces.iter().all(|f| !cur_faces.contains(f))
    });
    let first = candidates.next()?;
    if candidates.next().is_some() {
        return None;
    }
    Some(first)
}

fn eval_edge_ring(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    path: &str,
) -> Result<Vec<bool>> {
    require_domain(domain, &[SelectionDomain::Edge], "edge_ring", path)?;
    let start_id = parse_single_id_arg(val, "edge", path)?;
    let start_edge = mesh
        .edge(&start_id)
        .map_err(|_| invalid_selector(path, format!("mesh has no edge {}", quoted(&start_id))))?;

    let edges: Vec<Edge> = mesh.edges().collect();
    let mut visited = vec![false; mesh.places(Domain::Edge)];
    visited[start_edge.index()] = true;

    let mut queue = VecDeque::new();
    queue.push_back(start_edge);
    while let Some(cur) = queue.pop_front() {
        let corners = mesh.edge_corners(cur);
        if corners.len() > 2 {
            continue;
        }
        for corner in corners {
            let face = mesh.corner_face(corner);
            if mesh.face_corners(face).count() != 4 {
                continue;
            }
            let opposite_corner = mesh.next_corner(mesh.next_corner(corner));
            let opposite_edge = mesh.corner_edge(opposite_corner);
            if !visited[opposite_edge.index()] {
                visited[opposite_edge.index()] = true;
                queue.push_back(opposite_edge);
            }
        }
    }

    Ok(edges.into_iter().map(|e| visited[e.index()]).collect())
}

#[derive(Clone, Copy, PartialEq)]
struct OrdF64(f64);

impl Eq for OrdF64 {}

impl PartialOrd for OrdF64 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OrdF64 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

fn eval_shortest_path(
    mesh: &Mesh,
    domain: SelectionDomain,
    val: &JsonValue,
    path: &str,
) -> Result<Vec<bool>> {
    let obj = as_object(val, path, "shortest_path predicate")?;
    check_allowed_keys(obj, &["from", "to"], path)?;
    let from_id = obj
        .get("from")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid_selector(&format!("{path}/from"), "from is required"))?;
    let to_id = obj
        .get("to")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid_selector(&format!("{path}/to"), "to is required"))?;

    let all_ids = all_domain_ids(mesh, domain);
    let n = all_ids.len();
    let Some(start) = all_ids.iter().position(|id| id == from_id) else {
        return Err(invalid_selector(
            &format!("{path}/from"),
            format!("mesh has no {} {}", domain.as_str(), quoted(from_id)),
        ));
    };
    let Some(goal) = all_ids.iter().position(|id| id == to_id) else {
        return Err(invalid_selector(
            &format!("{path}/to"),
            format!("mesh has no {} {}", domain.as_str(), quoted(to_id)),
        ));
    };

    let positions: Vec<[f64; 3]> = match domain {
        SelectionDomain::Vertex => mesh.vertices().map(|v| mesh.position(v)).collect(),
        SelectionDomain::Edge => mesh
            .edges()
            .map(|e| {
                let [a, b] = mesh.edge_vertices(e).map(|v| mesh.position(v));
                [
                    0.5 * (a[0] + b[0]),
                    0.5 * (a[1] + b[1]),
                    0.5 * (a[2] + b[2]),
                ]
            })
            .collect(),
        SelectionDomain::Face => mesh.faces().map(|f| face_centroid(mesh, f)).collect(),
    };
    let adj = build_adjacency(mesh, domain);
    let mut dist = vec![f64::INFINITY; n];
    let mut prev: Vec<Option<usize>> = vec![None; n];
    let mut heap = BinaryHeap::new();
    dist[start] = 0.0;
    heap.push(Reverse((OrdF64(0.0), start)));

    while let Some(Reverse((OrdF64(d), u))) = heap.pop() {
        if d > dist[u] {
            continue;
        }
        if u == goal {
            break;
        }
        for &v in &adj[u] {
            let w = vec3_len(vec3_sub(positions[v], positions[u]));
            let nd = d + w;
            if nd < dist[v] {
                dist[v] = nd;
                prev[v] = Some(u);
                heap.push(Reverse((OrdF64(nd), v)));
            }
        }
    }

    let mut mask = vec![false; n];
    if dist[goal].is_finite() {
        let mut cur = Some(goal);
        while let Some(idx) = cur {
            mask[idx] = true;
            cur = prev[idx];
        }
    }
    Ok(mask)
}

fn eval_random(n: usize, val: &JsonValue, path: &str) -> Result<Vec<bool>> {
    let obj = as_object(val, path, "random predicate")?;
    check_allowed_keys(obj, &["ratio", "seed"], path)?;
    let ratio = as_finite_f64(
        obj.get("ratio")
            .ok_or_else(|| invalid_selector(&format!("{path}/ratio"), "ratio is required"))?,
        &format!("{path}/ratio"),
        "ratio",
    )?;
    if !(0.0..=1.0).contains(&ratio) {
        return Err(invalid_selector(
            &format!("{path}/ratio"),
            "ratio must be between 0.0 and 1.0",
        ));
    }
    let seed = obj.get("seed").and_then(JsonValue::as_u64).ok_or_else(|| {
        invalid_selector(&format!("{path}/seed"), "seed must be an unsigned integer")
    })?;

    let k = (((n as f64) * ratio).round() as usize).min(n);
    let mut indices: Vec<usize> = (0..n).collect();
    let mut state = seed;
    for i in 0..k {
        let span = (n - i) as u64;
        let j = i + (splitmix64(&mut state) % span) as usize;
        indices.swap(i, j);
    }
    let mut mask = vec![false; n];
    for &idx in &indices[..k] {
        mask[idx] = true;
    }
    Ok(mask)
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

// ---- Topology, adjacency & math helpers ----

fn all_domain_ids(mesh: &Mesh, domain: SelectionDomain) -> Vec<String> {
    match domain {
        SelectionDomain::Vertex => mesh.vertices().map(|v| mesh.id(v)).collect(),
        SelectionDomain::Edge => mesh.edges().map(|e| mesh.id(e)).collect(),
        SelectionDomain::Face => mesh.faces().map(|f| mesh.id(f)).collect(),
    }
}

fn ids_from_mask(mesh: &Mesh, domain: SelectionDomain, mask: &[bool]) -> Vec<String> {
    all_domain_ids(mesh, domain)
        .into_iter()
        .enumerate()
        .filter_map(|(i, id)| mask[i].then_some(id))
        .collect()
}

fn build_adjacency(mesh: &Mesh, domain: SelectionDomain) -> Vec<Vec<usize>> {
    match domain {
        SelectionDomain::Vertex => {
            let mut slot_to_pos = vec![usize::MAX; mesh.places(Domain::Vertex)];
            let verts: Vec<Vertex> = mesh.vertices().collect();
            for (pos, v) in verts.iter().enumerate() {
                slot_to_pos[v.index()] = pos;
            }
            verts
                .into_iter()
                .map(|v| {
                    let mut nbrs = BTreeSet::new();
                    for e in mesh.vertex_edges(v) {
                        let [a, b] = mesh.edge_vertices(e);
                        let other = if a == v { b } else { a };
                        nbrs.insert(slot_to_pos[other.index()]);
                    }
                    nbrs.into_iter().collect()
                })
                .collect()
        }
        SelectionDomain::Edge => {
            let mut slot_to_pos = vec![usize::MAX; mesh.places(Domain::Edge)];
            let edges: Vec<Edge> = mesh.edges().collect();
            for (pos, e) in edges.iter().enumerate() {
                slot_to_pos[e.index()] = pos;
            }
            edges
                .into_iter()
                .map(|e| {
                    let mut nbrs = BTreeSet::new();
                    for v in mesh.edge_vertices(e) {
                        for other in mesh.vertex_edges(v) {
                            if other != e {
                                nbrs.insert(slot_to_pos[other.index()]);
                            }
                        }
                    }
                    nbrs.into_iter().collect()
                })
                .collect()
        }
        SelectionDomain::Face => {
            let mut slot_to_pos = vec![usize::MAX; mesh.places(Domain::Face)];
            let faces: Vec<Face> = mesh.faces().collect();
            for (pos, f) in faces.iter().enumerate() {
                slot_to_pos[f.index()] = pos;
            }
            faces
                .into_iter()
                .map(|f| {
                    let mut nbrs = BTreeSet::new();
                    for c in mesh.face_corners(f) {
                        for other in mesh.edge_faces(mesh.corner_edge(c)) {
                            if other != f {
                                nbrs.insert(slot_to_pos[other.index()]);
                            }
                        }
                    }
                    nbrs.into_iter().collect()
                })
                .collect()
        }
    }
}

fn step_grow(adj: &[Vec<usize>], mut mask: Vec<bool>, steps: usize) -> Vec<bool> {
    for _ in 0..steps {
        let mut next = mask.clone();
        for (i, &sel) in mask.iter().enumerate() {
            if sel {
                for &nbr in &adj[i] {
                    next[nbr] = true;
                }
            }
        }
        if next == mask {
            break;
        }
        mask = next;
    }
    mask
}

fn step_shrink(adj: &[Vec<usize>], mut mask: Vec<bool>, steps: usize) -> Vec<bool> {
    for _ in 0..steps {
        let mut next = mask.clone();
        for (i, &sel) in mask.iter().enumerate() {
            if sel && adj[i].iter().any(|&nbr| !mask[nbr]) {
                next[i] = false;
            }
        }
        if next == mask {
            break;
        }
        mask = next;
    }
    mask
}

fn flood_fill(adj: &[Vec<usize>], seed: &[bool]) -> Vec<bool> {
    let mut visited = seed.to_vec();
    let mut queue = VecDeque::new();
    for (i, &s) in seed.iter().enumerate() {
        if s {
            queue.push_back(i);
        }
    }
    while let Some(u) = queue.pop_front() {
        for &v in &adj[u] {
            if !visited[v] {
                visited[v] = true;
                queue.push_back(v);
            }
        }
    }
    visited
}

fn is_edge_boundary(mesh: &Mesh, edge: Edge) -> bool {
    mesh.edge_corners(edge).len() == 1
}

fn is_edge_non_manifold(mesh: &Mesh, edge: Edge) -> bool {
    let corners = mesh.edge_corners(edge);
    corners.len() > 2
        || (corners.len() == 2 && mesh.corner_vertex(corners[0]) == mesh.corner_vertex(corners[1]))
}

fn is_vertex_non_manifold(mesh: &Mesh, vertex: Vertex) -> bool {
    let edges = mesh.vertex_edges(vertex);
    if edges.iter().any(|&e| is_edge_non_manifold(mesh, e)) {
        return true;
    }
    let mut face_set = BTreeSet::new();
    for &e in &edges {
        for f in mesh.edge_faces(e) {
            face_set.insert(f);
        }
    }
    if face_set.len() <= 1 {
        return false;
    }
    let faces: Vec<Face> = face_set.into_iter().collect();
    let mut parent: Vec<usize> = (0..faces.len()).collect();
    for &e in &edges {
        let of_edge = mesh.edge_faces(e);
        for pair in of_edge.windows(2) {
            let a = faces.binary_search(&pair[0]).expect("face present");
            let b = faces.binary_search(&pair[1]).expect("face present");
            let ra = root(&mut parent, a);
            let rb = root(&mut parent, b);
            parent[ra.max(rb)] = ra.min(rb);
        }
    }
    (0..faces.len())
        .filter(|&i| root(&mut parent, i) == i)
        .count()
        > 1
}

fn vec3_sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn vec3_dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn vec3_cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn vec3_len(v: [f64; 3]) -> f64 {
    libm::sqrt(vec3_dot(v, v))
}

fn vec3_normalize(v: [f64; 3]) -> Option<[f64; 3]> {
    let len = vec3_len(v);
    if !len.is_finite() || len <= ZERO_LEN_EPS {
        return None;
    }
    Some([v[0] / len, v[1] / len, v[2] / len])
}

fn angle_between_degrees(a: [f64; 3], b: [f64; 3]) -> f64 {
    let cos = vec3_dot(a, b).clamp(-1.0, 1.0);
    libm::acos(cos) * (180.0 / PI)
}

fn face_newell_normal(mesh: &Mesh, face: Face) -> [f64; 3] {
    let pts: Vec<[f64; 3]> = mesh
        .face_corners(face)
        .map(|c| mesh.position(mesh.corner_vertex(c)))
        .collect();
    if pts.len() < 3 {
        return [0.0; 3];
    }
    let origin = pts[0];
    let mut sum = [0.0; 3];
    for i in 0..pts.len() {
        let a = vec3_sub(pts[i], origin);
        let b = vec3_sub(pts[(i + 1) % pts.len()], origin);
        sum[0] += a[1] * b[2] - a[2] * b[1];
        sum[1] += a[2] * b[0] - a[0] * b[2];
        sum[2] += a[0] * b[1] - a[1] * b[0];
    }
    sum
}

fn face_unit_normal(mesh: &Mesh, face: Face) -> Option<[f64; 3]> {
    vec3_normalize(face_newell_normal(mesh, face))
}

fn vertex_unit_normal(mesh: &Mesh, vertex: Vertex) -> Option<[f64; 3]> {
    let mut faces = BTreeSet::new();
    for e in mesh.vertex_edges(vertex) {
        for f in mesh.edge_faces(e) {
            faces.insert(f);
        }
    }
    let mut sum = [0.0; 3];
    for f in faces {
        let n = face_newell_normal(mesh, f);
        sum[0] += n[0];
        sum[1] += n[1];
        sum[2] += n[2];
    }
    vec3_normalize(sum)
}

fn face_area(mesh: &Mesh, face: Face) -> f64 {
    let pts: Vec<[f64; 3]> = mesh
        .face_corners(face)
        .map(|c| mesh.position(mesh.corner_vertex(c)))
        .collect();
    let (tris, _) = tessellation::triangulate(&pts);
    tris.into_iter()
        .map(|[i, j, k]| {
            0.5 * vec3_len(vec3_cross(
                vec3_sub(pts[j], pts[i]),
                vec3_sub(pts[k], pts[i]),
            ))
        })
        .sum()
}

fn face_centroid(mesh: &Mesh, face: Face) -> [f64; 3] {
    let pts: Vec<[f64; 3]> = mesh
        .face_corners(face)
        .map(|c| mesh.position(mesh.corner_vertex(c)))
        .collect();
    let count = pts.len() as f64;
    let mut sum = [0.0; 3];
    for p in pts {
        sum[0] += p[0];
        sum[1] += p[1];
        sum[2] += p[2];
    }
    [sum[0] / count, sum[1] / count, sum[2] / count]
}

#[cfg(test)]
mod tests {
    use super::*;
    use formora_core::mesh::topology::AttributeType;

    fn unit_cube() -> Mesh {
        Mesh::from_faces(
            &[
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
                [1.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 1.0, 1.0],
            ],
            &[
                [0, 3, 2, 1],
                [4, 5, 6, 7],
                [0, 1, 5, 4],
                [2, 3, 7, 6],
                [0, 4, 7, 3],
                [1, 2, 6, 5],
            ],
        )
        .unwrap()
    }

    fn grid(nx: u32, ny: u32) -> Mesh {
        let mut pos = Vec::new();
        for y in 0..=ny {
            for x in 0..=nx {
                pos.push([f64::from(x), f64::from(y), 0.0]);
            }
        }
        let s = nx + 1;
        let mut faces = Vec::new();
        for y in 0..ny {
            for x in 0..nx {
                let v0 = y * s + x;
                faces.push(vec![v0, v0 + 1, v0 + s + 1, v0 + s]);
            }
        }
        Mesh::from_faces(&pos, &faces).unwrap()
    }

    #[test]
    fn combinators_all_any_not_and_depth_limit() {
        let mesh = unit_cube();
        let all_empty =
            evaluate_condition(&mesh, SelectionDomain::Face, &json!({"all": []}), 1, "/w").unwrap();
        assert!(all_empty.iter().all(|&b| b));
        let any_empty =
            evaluate_condition(&mesh, SelectionDomain::Face, &json!({"any": []}), 1, "/w").unwrap();
        assert!(any_empty.iter().all(|&b| !b));

        let both = evaluate_condition(
            &mesh,
            SelectionDomain::Face,
            &json!({"all": [{"sides": {"count": 4}}, {"boundary": false}]}),
            1,
            "/w",
        )
        .unwrap();
        assert_eq!(both.iter().filter(|&&b| b).count(), 6);

        let either = evaluate_condition(
            &mesh,
            SelectionDomain::Face,
            &json!({"any": [{"ids": ["f0"]}, {"ids": ["f5"]}]}),
            1,
            "/w",
        )
        .unwrap();
        assert_eq!(
            ids_from_mask(&mesh, SelectionDomain::Face, &either),
            vec!["f0", "f5"]
        );

        let mut d8 = json!({"boundary": false});
        for _ in 0..7 {
            d8 = json!({"not": d8});
        }
        assert!(evaluate_condition(&mesh, SelectionDomain::Face, &d8, 1, "/w").is_ok());
        assert_eq!(
            evaluate_condition(&mesh, SelectionDomain::Face, &json!({"not": d8}), 1, "/w")
                .unwrap_err()
                .code,
            Code::MeshInvalidSelector
        );
    }

    #[test]
    fn attribute_all_types_and_ops_and_errors() {
        let mut mesh = unit_cube();
        mesh.add_layer("flag", Domain::Face, AttributeType::Bool)
            .unwrap();
        mesh.add_layer("score", Domain::Face, AttributeType::I64)
            .unwrap();
        mesh.add_layer("wt", Domain::Face, AttributeType::F64)
            .unwrap();
        mesh.add_layer("label", Domain::Face, AttributeType::String)
            .unwrap();
        mesh.add_layer("uv", Domain::Face, AttributeType::Vec2)
            .unwrap();
        mesh.add_layer("nrm", Domain::Face, AttributeType::Vec3)
            .unwrap();
        mesh.add_layer("col", Domain::Face, AttributeType::Vec4)
            .unwrap();
        mesh.add_layer("material_slot", Domain::Face, AttributeType::I64)
            .unwrap();
        let all_faces: Vec<Face> = mesh.faces().collect();
        for f in all_faces {
            mesh.set_value("material_slot", f, Attr::I64(-1)).unwrap();
        }
        let f1 = mesh.face("f1").unwrap();
        mesh.set_value("flag", f1, Attr::Bool(true)).unwrap();
        mesh.set_value("score", f1, Attr::I64(5)).unwrap();
        mesh.set_value("wt", f1, Attr::F64(2.5)).unwrap();
        mesh.set_value("label", f1, Attr::String("top".into()))
            .unwrap();
        mesh.set_value("uv", f1, Attr::Vec2([1.0, 2.0])).unwrap();
        mesh.set_value("nrm", f1, Attr::Vec3([0.0, 0.0, 1.0]))
            .unwrap();
        mesh.set_value("col", f1, Attr::Vec4([1.0, 0.0, 0.0, 1.0]))
            .unwrap();
        mesh.set_value("material_slot", f1, Attr::I64(2)).unwrap();

        for (cond, expected) in [
            (
                json!({"attribute": {"name": "flag", "op": "eq", "value": true}}),
                vec!["f1"],
            ),
            (
                json!({"attribute": {"name": "score", "op": "gt", "value": 4}}),
                vec!["f1"],
            ),
            (
                json!({"attribute": {"name": "score", "op": "lt", "value": 5}}),
                vec!["f0", "f2", "f3", "f4", "f5"],
            ),
            (
                json!({"attribute": {"name": "score", "op": "le", "value": 0}}),
                vec!["f0", "f2", "f3", "f4", "f5"],
            ),
            (
                json!({"attribute": {"name": "score", "op": "ne", "value": 0}}),
                vec!["f1"],
            ),
            (
                json!({"attribute": {"name": "wt", "op": "ge", "value": 2.5}}),
                vec!["f1"],
            ),
            (
                json!({"attribute": {"name": "label", "op": "eq", "value": "top"}}),
                vec!["f1"],
            ),
            (
                json!({"attribute": {"name": "uv", "op": "eq", "value": [1.0, 2.0]}}),
                vec!["f1"],
            ),
            (
                json!({"attribute": {"name": "nrm", "op": "eq", "value": [0.0, 0.0, 1.0]}}),
                vec!["f1"],
            ),
            (
                json!({"attribute": {"name": "col", "op": "eq", "value": [1.0, 0.0, 0.0, 1.0]}}),
                vec!["f1"],
            ),
            (
                json!({"attribute": {"name": "col", "op": "ne", "value": [0.0, 0.0, 0.0, 0.0]}}),
                vec!["f1"],
            ),
            (json!({"material": 2}), vec!["f1"]),
            (json!({"material": {"slot": 2}}), vec!["f1"]),
            (
                json!({"material": {"slot": null}}),
                vec!["f0", "f2", "f3", "f4", "f5"],
            ),
        ] {
            let mask = evaluate_condition(&mesh, SelectionDomain::Face, &cond, 1, "/w").unwrap();
            assert_eq!(
                ids_from_mask(&mesh, SelectionDomain::Face, &mask),
                expected,
                "{cond}"
            );
        }

        // Invalid ops / types / domains
        for bad in [
            json!({"attribute": {"name": "flag", "op": "gt", "value": true}}),
            json!({"attribute": {"name": "uv", "op": "lt", "value": [1.0, 2.0]}}),
            json!({"attribute": {"name": "nrm", "op": "lt", "value": [0.0, 0.0, 1.0]}}),
            json!({"attribute": {"name": "col", "op": "lt", "value": [0.0, 0.0, 0.0, 0.0]}}),
            json!({"attribute": {"name": "missing", "op": "eq", "value": 1}}),
            json!({"attribute": {"name": "flag", "op": "bad", "value": true}}),
            json!({"material": -2}),
            json!({"material": {"slot": -2}}),
            json!({"material": "bad"}),
        ] {
            assert_eq!(
                evaluate_condition(&mesh, SelectionDomain::Face, &bad, 1, "/w")
                    .unwrap_err()
                    .code,
                Code::MeshInvalidSelector,
                "{bad}"
            );
        }
        assert_eq!(
            evaluate_condition(
                &mesh,
                SelectionDomain::Edge,
                &json!({"attribute": {"name": "flag", "op": "eq", "value": true}}),
                1,
                "/w"
            )
            .unwrap_err()
            .code,
            Code::MeshInvalidSelector
        );
    }

    #[test]
    fn linked_shortest_path_edge_loop_and_non_manifold() {
        let g = grid(2, 1);
        let linked = evaluate_condition(
            &g,
            SelectionDomain::Face,
            &json!({"linked": {"seed": {"ids": ["f0"]}}}),
            1,
            "/w",
        )
        .unwrap();
        assert_eq!(
            ids_from_mask(&g, SelectionDomain::Face, &linked),
            vec!["f0", "f1"]
        );

        // Boundary edge loop walks bottom row of 2x1 grid -> 2 edges.
        let bl = evaluate_condition(
            &g,
            SelectionDomain::Edge,
            &json!({"edge_loop": "e0"}),
            1,
            "/w",
        )
        .unwrap();
        assert_eq!(bl.iter().filter(|&&b| b).count(), 2);

        // Edge shortest path & face shortest path
        let ep = evaluate_condition(
            &g,
            SelectionDomain::Edge,
            &json!({"shortest_path": {"from": "e0", "to": "e0"}}),
            1,
            "/w",
        )
        .unwrap();
        assert_eq!(ids_from_mask(&g, SelectionDomain::Edge, &ep), vec!["e0"]);

        let fp = evaluate_condition(
            &g,
            SelectionDomain::Face,
            &json!({"shortest_path": {"from": "f0", "to": "f1"}}),
            1,
            "/w",
        )
        .unwrap();
        assert_eq!(
            ids_from_mask(&g, SelectionDomain::Face, &fp),
            vec!["f0", "f1"]
        );

        // Non-manifold T-edge: 3 triangles sharing edge (0,1).
        let nm_mesh = Mesh::from_faces(
            &[
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, -1.0, 0.0],
                [0.0, 0.0, 1.0],
            ],
            &[[0, 1, 2], [0, 1, 3], [0, 1, 4]],
        )
        .unwrap();
        assert_eq!(
            evaluate_condition(
                &nm_mesh,
                SelectionDomain::Edge,
                &json!({"non_manifold": true}),
                1,
                "/w"
            )
            .unwrap()
            .iter()
            .filter(|&&b| b)
            .count(),
            1
        );
        assert_eq!(
            evaluate_condition(
                &nm_mesh,
                SelectionDomain::Vertex,
                &json!({"non_manifold": true}),
                1,
                "/w"
            )
            .unwrap()
            .iter()
            .filter(|&&b| b)
            .count(),
            2
        );
        assert_eq!(
            evaluate_condition(
                &nm_mesh,
                SelectionDomain::Face,
                &json!({"non_manifold": true}),
                1,
                "/w"
            )
            .unwrap()
            .iter()
            .filter(|&&b| b)
            .count(),
            3
        );
    }

    #[test]
    fn vertex_normal_and_disconnected_shortest_path() {
        let g = grid(1, 1);
        let vn = evaluate_condition(
            &g,
            SelectionDomain::Vertex,
            &json!({"normal": {"direction": [0, 0, 1], "angle_degrees": 1}}),
            1,
            "/w",
        )
        .unwrap();
        assert_eq!(vn.iter().filter(|&&b| b).count(), 4);

        // Two disconnected quads -> shortest_path returns empty.
        let disc = Mesh::from_faces(
            &[
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
                [5.0, 0.0, 0.0],
                [6.0, 0.0, 0.0],
                [6.0, 1.0, 0.0],
                [5.0, 1.0, 0.0],
            ],
            &[[0, 1, 2, 3], [4, 5, 6, 7]],
        )
        .unwrap();
        let path = evaluate_condition(
            &disc,
            SelectionDomain::Face,
            &json!({"shortest_path": {"from": "f0", "to": "f1"}}),
            1,
            "/w",
        )
        .unwrap();
        assert!(path.iter().all(|&b| !b));
    }

    #[test]
    fn validation_rejects_malformed_predicates() {
        let mesh = unit_cube();
        for (domain, bad) in [
            (
                SelectionDomain::Face,
                json!({"normal": {"direction": [0, 0, 0], "angle_degrees": 1}}),
            ),
            (
                SelectionDomain::Face,
                json!({"normal": {"direction": [0, 0, 1], "angle_degrees": 200}}),
            ),
            (
                SelectionDomain::Edge,
                json!({"normal": {"direction": [0, 0, 1], "angle_degrees": 1}}),
            ),
            (
                SelectionDomain::Face,
                json!({"box": {"min": [2, 0, 0], "max": [1, 1, 1]}}),
            ),
            (
                SelectionDomain::Face,
                json!({"box": {"min": [0, 0, 0], "max": [1, 1, 1], "epsilon": -1}}),
            ),
            (
                SelectionDomain::Face,
                json!({"sphere": {"center": [0, 0, 0], "radius": -1}}),
            ),
            (
                SelectionDomain::Face,
                json!({"halfspace": {"normal": [0, 0, 0]}}),
            ),
            (SelectionDomain::Face, json!({"area": {"min": 2, "max": 1}})),
            (SelectionDomain::Face, json!({"area": {"min": -1}})),
            (SelectionDomain::Face, json!({"area": {}})),
            (SelectionDomain::Face, json!({"length": {"min": 0}})),
            (
                SelectionDomain::Face,
                json!({"index": {"min": 3, "max": 1}}),
            ),
            (SelectionDomain::Face, json!({"index": {}})),
            (
                SelectionDomain::Face,
                json!({"sides": {"count": 4, "min": 3}}),
            ),
            (SelectionDomain::Edge, json!({"sides": 4})),
            (
                SelectionDomain::Face,
                json!({"valence": {"min": 5, "max": 1}}),
            ),
            (
                SelectionDomain::Face,
                json!({"sharp": {"angle_degrees": 30}}),
            ),
            (SelectionDomain::Face, json!({"linked": {}})),
            (SelectionDomain::Edge, json!({"edge_loop": "missing"})),
            (SelectionDomain::Edge, json!({"edge_ring": "missing"})),
            (SelectionDomain::Face, json!({"edge_loop": "e0"})),
            (SelectionDomain::Face, json!({"edge_ring": "e0"})),
            (
                SelectionDomain::Vertex,
                json!({"shortest_path": {"from": "v0", "to": "v999"}}),
            ),
            (
                SelectionDomain::Face,
                json!({"random": {"ratio": 1.5, "seed": 1}}),
            ),
            (SelectionDomain::Face, json!({"random": {"ratio": 0.5}})),
            (SelectionDomain::Face, json!({"ids": [""]})),
            (SelectionDomain::Face, json!({"boundary": "yes"})),
            (SelectionDomain::Face, json!({"non_manifold": 1})),
            (SelectionDomain::Face, json!({"all": "bad"})),
            (SelectionDomain::Face, json!({"any": "bad"})),
        ] {
            assert_eq!(
                evaluate_condition(&mesh, domain, &bad, 1, "/w")
                    .unwrap_err()
                    .code,
                Code::MeshInvalidSelector,
                "{domain:?} {bad}"
            );
        }
    }

    #[test]
    fn resolve_selector_domain_mismatch_and_grow_edges() {
        let mut scene = Scene::default();
        let mesh = unit_cube();
        scene
            .mesh_assets
            .insert("cube".into(), MeshHandle::from_topology(mesh.clone(), None));
        scene.mesh_selections.insert(
            "cube".into(),
            [(
                "top".into(),
                NamedSelection {
                    domain: SelectionDomain::Face,
                    ids: vec!["f1".into(), "f999".into()],
                },
            )]
            .into_iter()
            .collect(),
        );
        let ok = resolve_selector(
            &scene,
            "cube",
            &mesh,
            &SelectorInput::Name("top".into()),
            Some(SelectionDomain::Face),
            "/sel",
        )
        .unwrap();
        assert_eq!(ok.ids, vec!["f1"]);
        assert!(!ok.empty);

        assert_eq!(
            resolve_selector(
                &scene,
                "cube",
                &mesh,
                &SelectorInput::Name("top".into()),
                Some(SelectionDomain::Vertex),
                "/sel",
            )
            .unwrap_err()
            .code,
            Code::MeshInvalidSelector
        );
        assert_eq!(
            resolve_selector(
                &scene,
                "cube",
                &mesh,
                &SelectorInput::Inline(InlineSelector {
                    domain: SelectionDomain::Edge,
                    condition: json!({"boundary": false}),
                }),
                Some(SelectionDomain::Face),
                "/sel",
            )
            .unwrap_err()
            .code,
            Code::MeshInvalidSelector
        );

        let g = grid(2, 1);
        let edge_adj = build_adjacency(&g, SelectionDomain::Edge);
        let mut seed = vec![false; g.count(Domain::Edge)];
        seed[0] = true;
        let grown = step_grow(&edge_adj, seed, 1);
        assert!(grown.iter().filter(|&&b| b).count() > 1);
        let shrunk = step_shrink(&edge_adj, grown, 10);
        assert!(shrunk.iter().all(|&b| !b));
    }

    #[test]
    fn pinch_vertex_is_non_manifold() {
        // Two triangles sharing only vertex 0 (bow-tie).
        let mesh = Mesh::from_faces(
            &[
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [-1.0, 0.0, 0.0],
                [0.0, -1.0, 0.0],
            ],
            &[[0, 1, 2], [0, 3, 4]],
        )
        .unwrap();
        assert!(is_vertex_non_manifold(&mesh, mesh.vertex("v0").unwrap()));
        assert!(!is_vertex_non_manifold(&mesh, mesh.vertex("v1").unwrap()));

        // Manifold vertex with 4 edge-sharing faces exercises union-find merge.
        let g = grid(2, 2);
        assert!(!is_vertex_non_manifold(&g, g.vertex("v4").unwrap()));
    }

    #[test]
    fn extra_branches_for_coverage() {
        let g = grid(2, 2);
        // valence on edge and face
        assert!(
            evaluate_condition(&g, SelectionDomain::Edge, &json!({"valence": 2}), 1, "/w")
                .unwrap()
                .iter()
                .any(|&b| b)
        );
        assert!(
            evaluate_condition(&g, SelectionDomain::Face, &json!({"valence": 2}), 1, "/w")
                .unwrap()
                .iter()
                .all(|&b| b)
        );
        // boundary on vertex and face
        assert_eq!(
            evaluate_condition(
                &g,
                SelectionDomain::Vertex,
                &json!({"boundary": true}),
                1,
                "/w"
            )
            .unwrap()
            .iter()
            .filter(|&&b| b)
            .count(),
            8
        );
        assert_eq!(
            evaluate_condition(
                &g,
                SelectionDomain::Face,
                &json!({"boundary": true}),
                1,
                "/w"
            )
            .unwrap()
            .iter()
            .filter(|&&b| b)
            .count(),
            4
        );
        // edge_ring stops cleanly on triangles and non-manifold edges
        let nm_tri = Mesh::from_faces(
            &[
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, -1.0, 0.0],
                [0.0, 0.0, 1.0],
            ],
            &[[0, 1, 2], [0, 1, 3], [0, 1, 4]],
        )
        .unwrap();
        assert_eq!(
            evaluate_condition(
                &nm_tri,
                SelectionDomain::Edge,
                &json!({"edge_ring": "e0"}),
                1,
                "/w"
            )
            .unwrap()
            .iter()
            .filter(|&&b| b)
            .count(),
            1
        );
        assert_eq!(
            evaluate_condition(
                &nm_tri,
                SelectionDomain::Edge,
                &json!({"edge_ring": "e1"}),
                1,
                "/w"
            )
            .unwrap()
            .iter()
            .filter(|&&b| b)
            .count(),
            1
        );
        // sharp returns false on boundary and degenerate face edges
        let deg = Mesh::from_faces(
            &[
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [2.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
            ],
            &[[0, 1, 2], [0, 1, 3]],
        )
        .unwrap();
        assert!(
            evaluate_condition(
                &deg,
                SelectionDomain::Edge,
                &json!({"sharp": {"angle_degrees": 0}}),
                1,
                "/w"
            )
            .unwrap()
            .iter()
            .all(|&b| !b)
        );
        // Unknown keys and malformed values across parsers
        for (domain, bad) in [
            (
                SelectionDomain::Face,
                json!({"box": {"min": [0, 0, 0], "max": [1, 1, 1], "extra": 1}}),
            ),
            (
                SelectionDomain::Face,
                json!({"box": {"min": [0, 0, 0], "max": [1, 1, 1], "epsilon": "x"}}),
            ),
            (SelectionDomain::Face, json!({"index": {"min": "a"}})),
            (SelectionDomain::Face, json!({"index": {"max": -1}})),
            (SelectionDomain::Face, json!({"sides": {"count": "x"}})),
            (SelectionDomain::Face, json!({"area": {"max": -1}})),
            (
                SelectionDomain::Vertex,
                json!({"shortest_path": {"from": "v999", "to": "v0"}}),
            ),
            (SelectionDomain::Face, json!({"ids": "not_array"})),
            (
                SelectionDomain::Face,
                json!({"normal": {"direction": [1, 0], "angle_degrees": 1}}),
            ),
            (
                SelectionDomain::Face,
                json!({"normal": {"direction": [0, 0, 1], "angle_degrees": "x"}}),
            ),
            (
                SelectionDomain::Face,
                json!({"halfspace": {"point": "bad", "normal": [0, 0, 1]}}),
            ),
            (
                SelectionDomain::Face,
                json!({"sphere": {"center": [0, 0, 0], "radius": "x"}}),
            ),
            (
                SelectionDomain::Edge,
                json!({"sharp": {"angle_degrees": "x"}}),
            ),
            (
                SelectionDomain::Face,
                json!({"random": {"ratio": "x", "seed": 1}}),
            ),
            (SelectionDomain::Face, json!({"material": {"slot": "x"}})),
            (SelectionDomain::Face, json!({"material": {"slot": 1.5}})),
            (SelectionDomain::Face, json!({"material": 1.5})),
        ] {
            assert_eq!(
                evaluate_condition(&g, domain, &bad, 1, "/w")
                    .unwrap_err()
                    .code,
                Code::MeshInvalidSelector,
                "{domain:?} {bad}"
            );
        }
        // face_unit_normal on degenerate face is None
        assert!(face_unit_normal(&deg, deg.face("f0").unwrap()).is_none());
        // grow_op out-of-range steps via library helper
        let mut scene = Scene::default();
        scene
            .mesh_assets
            .insert("g".into(), MeshHandle::from_topology(g, None));
        let mut registry = Registry::new();
        register(&mut registry).unwrap();
        let err = registry
            .call(
                "mesh.selection_grow",
                json!({"mesh": "g", "selection": {"domain": "face", "where": {"ids": ["f0"]}}, "steps": 10001}),
                Some(formora_core::operation::Project::of(&scene)),
                Default::default(),
            )
            .unwrap_err();
        assert_eq!(err.code, Code::InputInvalid);
    }

    #[test]
    fn more_edge_cases_for_high_coverage() {
        let mut m = grid(1, 1);
        m.add_layer("b", Domain::Vertex, AttributeType::Bool)
            .unwrap();
        m.add_layer("e", Domain::Edge, AttributeType::I64).unwrap();
        m.add_layer("u", Domain::Face, AttributeType::Vec2).unwrap();
        m.add_layer("n", Domain::Face, AttributeType::Vec3).unwrap();
        m.add_layer("c", Domain::Face, AttributeType::Vec4).unwrap();
        m.add_layer("f", Domain::Face, AttributeType::F64).unwrap();
        m.add_layer("s", Domain::Face, AttributeType::String)
            .unwrap();
        m.add_layer("fl", Domain::Face, AttributeType::Bool)
            .unwrap();

        // Vertex and edge attribute queries + bool/vec2/vec3 ne
        assert_eq!(
            evaluate_condition(
                &m,
                SelectionDomain::Vertex,
                &json!({"attribute": {"name": "b", "op": "ne", "value": true}}),
                1,
                "/w"
            )
            .unwrap()
            .iter()
            .filter(|&&x| x)
            .count(),
            4
        );
        assert_eq!(
            evaluate_condition(
                &m,
                SelectionDomain::Edge,
                &json!({"attribute": {"name": "e", "op": "eq", "value": 0}}),
                1,
                "/w"
            )
            .unwrap()
            .iter()
            .filter(|&&x| x)
            .count(),
            4
        );
        for cond in [
            json!({"attribute": {"name": "fl", "op": "ne", "value": true}}),
            json!({"attribute": {"name": "u", "op": "ne", "value": [1.0, 2.0]}}),
            json!({"attribute": {"name": "n", "op": "ne", "value": [1.0, 2.0, 3.0]}}),
            json!({"attribute": {"name": "c", "op": "ne", "value": [1.0, 2.0, 3.0, 4.0]}}),
            json!({"linked": {"ids": ["f0"]}}),
        ] {
            assert!(
                evaluate_condition(&m, SelectionDomain::Face, &cond, 1, "/w").is_ok(),
                "{cond}"
            );
        }

        // Degenerate face normal returns false
        let deg = Mesh::from_faces(
            &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]],
            &[[0, 1, 2]],
        )
        .unwrap();
        assert_eq!(
            evaluate_condition(
                &deg,
                SelectionDomain::Face,
                &json!({"normal": {"direction": [0, 0, 1], "angle_degrees": 90}}),
                1,
                "/w"
            )
            .unwrap(),
            vec![false]
        );

        // Missing required fields & attribute type errors
        for (domain, bad) in [
            (
                SelectionDomain::Face,
                json!({"normal": {"direction": [0, 0, 1]}}),
            ),
            (SelectionDomain::Face, json!({"box": {"max": [1, 1, 1]}})),
            (SelectionDomain::Face, json!({"box": {"min": [0, 0, 0]}})),
            (SelectionDomain::Face, json!({"sphere": {"radius": 1}})),
            (SelectionDomain::Edge, json!({"sharp": {}})),
            (SelectionDomain::Edge, json!({"edge_loop": ""})),
            (
                SelectionDomain::Face,
                json!({"attribute": {"name": "fl", "op": "eq", "value": 1}}),
            ),
            (
                SelectionDomain::Edge,
                json!({"attribute": {"name": "e", "op": "eq", "value": "x"}}),
            ),
            (
                SelectionDomain::Face,
                json!({"attribute": {"name": "f", "op": "eq", "value": "x"}}),
            ),
            (
                SelectionDomain::Face,
                json!({"attribute": {"name": "s", "op": "eq", "value": 1}}),
            ),
            (
                SelectionDomain::Face,
                json!({"attribute": {"name": "u", "op": "eq", "value": [1]}}),
            ),
        ] {
            assert_eq!(
                evaluate_condition(&m, domain, &bad, 1, "/w")
                    .unwrap_err()
                    .code,
                Code::MeshInvalidSelector,
                "{domain:?} {bad}"
            );
        }
    }
}
