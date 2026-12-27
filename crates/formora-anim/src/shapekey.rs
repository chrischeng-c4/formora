//! Relative shape key evaluation (`Stage::ShapeKey`) and operations (`shapekey.*`).
//! See `docs/animation.md`.
use crate::eval::sample_scene;
use formora_core::anim::{PropertyTarget, parse_target};
use formora_core::error::{Code, Error, quoted};
use formora_core::evaluated::{EvaluatedScene, Evaluator, Stage};
use formora_core::mesh::MeshAsset;
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::scene::{Scene, check_new_id};
use formora_core::shapekey::{
    DEFAULT_MAX_VALUE, DEFAULT_MIN_VALUE, MAX_SHAPE_KEYS_PER_MESH, MeshShapeKeys, ShapeKey,
    ShapeKeyDeltaHandle, SparseDelta, check_not_stale, check_value_and_range, encode_deltas,
    is_zero_delta, normalize_zero, topology_sha256,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, json};
use std::collections::{BTreeMap, BTreeSet};

const DEFAULT_QUERY_LIMIT: usize = 100;
const MAX_QUERY_LIMIT: usize = 1000;

/// Returns the canonical `Stage::ShapeKey` evaluator registered with core.
pub fn evaluator() -> Evaluator {
    Evaluator {
        stage: Stage::ShapeKey,
        name: "shapekey",
        run: evaluate_scene,
    }
}

/// Registers the `Stage::ShapeKey` evaluator and all `shapekey.*` operations.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    registry.add_evaluator(evaluator())?;

    let mesh = || {
        (
            "mesh.set_asset",
            json!({
                "mesh": "body",
                "asset": {
                    "vertices": {
                        "v0": [0.0, 0.0, 0.0],
                        "v1": [1.0, 0.0, 0.0],
                        "v2": [0.0, 1.0, 0.0]
                    },
                    "triangles": {
                        "t0": {
                            "vertices": ["v0", "v1", "v2"],
                            "uv_layers": {},
                            "corner_normals": null,
                            "material_slot": null
                        }
                    },
                    "material_slots": []
                }
            }),
        )
    };
    let key = || {
        (
            "shapekey.create",
            json!({
                "mesh": "body",
                "key": "smile",
                "offsets": [{"vertex": 2, "delta": [0.0, 0.0, 0.01]}]
            }),
        )
    };

    for operation in [
        Operation::edit(
            "shapekey.create",
            "Create a relative shape key from sparse vertex offsets or a same-topology target mesh",
            create,
        )
        .example_after(
            [mesh()],
            json!({
                "mesh": "body",
                "key": "smile",
                "offsets": [{"vertex": 2, "delta": [0.0, 0.0, 0.01]}]
            }),
        ),
        Operation::edit(
            "shapekey.set",
            "Update a shape key's value, range bounds or muted flag",
            set,
        )
        .example_after(
            [mesh(), key()],
            json!({"mesh": "body", "key": "smile", "value": 0.5}),
        ),
        Operation::edit(
            "shapekey.remove",
            "Remove a shape key from a mesh unless referenced by an action or driver",
            remove,
        )
        .example_after([mesh(), key()], json!({"mesh": "body", "key": "smile"})),
        Operation::query(
            "shapekey.query",
            "List shape keys on a mesh or query blended vertex positions at an optional action/time",
            query,
        )
        .example_after(
            [mesh(), key()],
            json!({"mesh": "body", "vertex": 2}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

fn mesh_not_found(path: &str, mesh_id: &str) -> Error {
    Error::new(
        Code::MeshNotFound,
        path,
        format!("mesh asset {} does not exist", quoted(mesh_id)),
    )
}

fn load_mesh<'a>(scene: &'a Scene, path: &str, mesh_id: &str) -> Result<&'a MeshAsset> {
    if !scene.mesh_assets.contains_key(mesh_id) {
        return Err(mesh_not_found(path, mesh_id));
    }
    scene.mesh(mesh_id)
}

fn key_not_found(mesh_id: &str, key_name: &str) -> Error {
    Error::new(
        Code::ShapekeyNotFound,
        "/key",
        format!(
            "mesh {} has no shape key {}",
            quoted(mesh_id),
            quoted(key_name)
        ),
    )
}

fn has_shapekey_driver(scene: &Scene, mesh_filter: Option<&str>) -> bool {
    scene.drivers.keys().any(|ptr| match parse_target(ptr) {
        Some(PropertyTarget::ShapeKeyValue { mesh, .. }) => {
            mesh_filter.is_none_or(|f| f == mesh.as_str())
        }
        _ => false,
    })
}

fn effective_weight(
    key_name: &str,
    mesh_id: &str,
    key: &ShapeKey,
    sampled: Option<&BTreeMap<String, f64>>,
) -> Result<f64> {
    let raw = match sampled {
        Some(values) => {
            let ptr = format!("/shape_keys/{mesh_id}/keys/{key_name}/value");
            values.get(&ptr).copied().unwrap_or(key.value)
        }
        None => key.value,
    };
    if !raw.is_finite() {
        return Err(Error::new(
            Code::ShapekeyValueNotFinite,
            format!("/shape_keys/{mesh_id}/keys/{key_name}/value"),
            format!(
                "evaluated weight for shape key {} on mesh {} is not finite",
                quoted(key_name),
                quoted(mesh_id)
            ),
        ));
    }
    Ok(raw.clamp(key.min, key.max))
}

/// Applies shape keys to `basis` using `weights` and returns modified vertex positions if any
/// non-muted key has a non-zero effective weight. Returns `None` when basis stays bit-identical.
fn apply_weights_to_positions(
    mesh_id: &str,
    basis: &MeshAsset,
    mesh_keys: &MeshShapeKeys,
    sampled: Option<&BTreeMap<String, f64>>,
) -> Result<Option<Vec<[f64; 3]>>> {
    check_not_stale(mesh_id, basis, mesh_keys)?;
    let mut active: Vec<(&str, &ShapeKey, f64)> = Vec::new();
    for (key_name, key) in &mesh_keys.keys {
        if key.muted {
            continue;
        }
        let w = effective_weight(key_name, mesh_id, key, sampled)?;
        if w != 0.0 {
            active.push((key_name.as_str(), key, w));
        }
    }
    if active.is_empty() {
        return Ok(None);
    }
    let mut positions: Vec<[f64; 3]> = basis.vertices.values().copied().collect();
    for (key_name, key, weight) in active {
        let data = key.asset.get()?;
        if data.basis_vertex_count as usize != positions.len() {
            return Err(Error::new(
                Code::ShapekeyStale,
                format!("/shape_keys/{mesh_id}/keys/{key_name}"),
                format!(
                    "shape key {} on mesh {} has mismatched basis vertex count",
                    quoted(key_name),
                    quoted(mesh_id)
                ),
            ));
        }
        for entry in &data.deltas {
            let pos = &mut positions[entry.vertex as usize];
            for (coord, delta) in pos.iter_mut().zip(entry.delta) {
                *coord += weight * delta;
                if !coord.is_finite() {
                    return Err(Error::new(
                        Code::ShapekeyValueNotFinite,
                        format!("/shape_keys/{mesh_id}/keys/{key_name}"),
                        format!(
                            "blending shape key {} on mesh {} produced a non-finite vertex coordinate",
                            quoted(key_name),
                            quoted(mesh_id)
                        ),
                    ));
                }
            }
        }
    }
    Ok(Some(positions))
}

fn evaluate_scene(scene: &Scene, evaluated: &mut EvaluatedScene) -> Result<()> {
    if scene.shape_keys.is_empty() {
        return Ok(());
    }
    let sampled = if has_shapekey_driver(scene, None) {
        Some(sample_scene(scene, None, scene.time_seconds)?)
    } else {
        None
    };
    for (mesh_id, mesh_keys) in &scene.shape_keys {
        let Some(eval_mesh) = evaluated.meshes.get_mut(mesh_id) else {
            continue;
        };
        let basis = eval_mesh.mesh.get()?;
        let Some(positions) =
            apply_weights_to_positions(mesh_id, basis, mesh_keys, sampled.as_ref())?
        else {
            continue;
        };
        let asset = eval_mesh.mesh.make_mut()?;
        for (dst, src) in asset.vertices.values_mut().zip(positions) {
            *dst = src;
        }
    }
    Ok(())
}

// ---- shapekey.create ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct VertexOffset {
    /// Zero-based vertex index in sorted vertex ID order.
    vertex: u64,
    /// Relative displacement [dx, dy, dz] in metres.
    delta: [f64; 3],
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateInput {
    /// Existing basis mesh asset ID.
    mesh: String,
    /// New shape key name (1 to 128 of A-Z a-z 0-9 _ -).
    #[schemars(length(min = 1, max = 128))]
    key: String,
    /// Sparse relative vertex displacements. Mutually exclusive with target_mesh.
    offsets: Option<Vec<VertexOffset>>,
    /// Existing same-topology target mesh asset ID to diff against mesh. Mutually exclusive with offsets.
    target_mesh: Option<String>,
    /// Initial resting blend weight (default 0.0).
    value: Option<f64>,
    /// Minimum allowed weight (default 0.0, within [-10.0, 10.0]).
    min: Option<f64>,
    /// Maximum allowed weight (default 1.0, within [-10.0, 10.0]).
    max: Option<f64>,
    /// When true, exclude this key from evaluation (default false).
    muted: Option<bool>,
}

#[derive(Serialize, JsonSchema)]
struct CreateResult {
    /// Mesh asset ID.
    mesh: String,
    /// Created shape key name.
    key: String,
    /// Content-addressed SHA-256 ID of the sparse binary delta asset in assets/.
    asset: String,
    /// Number of non-zero sparse deltas stored in the asset.
    delta_count: u32,
    /// Basis mesh topology SHA-256 digest.
    topology_sha256: String,
}

fn create(cx: &mut EditContext, input: CreateInput) -> Result<CreateResult> {
    check_new_id("/key", &input.key)?;
    if input.offsets.is_some() == input.target_mesh.is_some() {
        return Err(Error::new(
            Code::InputInvalid,
            "",
            "provide exactly one of offsets or target_mesh",
        ));
    }
    let min = input.min.unwrap_or(DEFAULT_MIN_VALUE);
    let max = input.max.unwrap_or(DEFAULT_MAX_VALUE);
    let value = input.value.unwrap_or(0.0);
    check_value_and_range(value, min, max)?;
    let muted = input.muted.unwrap_or(false);

    let (basis_count, basis_hash, deltas) = {
        let scene = cx.scene();
        let basis_asset = load_mesh(scene, "/mesh", &input.mesh)?;
        let basis_count = basis_asset.vertices.len();
        let basis_count_u32 = u32::try_from(basis_count).map_err(|_| {
            Error::new(
                Code::LimitExceeded,
                "/mesh",
                "mesh vertex count exceeds u32 range",
            )
        })?;
        let basis_hash = topology_sha256(basis_asset);
        if let Some(existing) = scene.shape_keys.get(&input.mesh) {
            check_not_stale(&input.mesh, basis_asset, existing)?;
            if existing.keys.contains_key(&input.key) {
                return Err(Error::new(
                    Code::ShapekeyNameConflict,
                    "/key",
                    format!(
                        "shape key {} already exists on mesh {}",
                        quoted(&input.key),
                        quoted(&input.mesh)
                    ),
                ));
            }
            if existing.keys.len() >= MAX_SHAPE_KEYS_PER_MESH {
                return Err(Error::new(
                    Code::ShapekeyLimitExceeded,
                    "/key",
                    format!(
                        "mesh {} already has {MAX_SHAPE_KEYS_PER_MESH} shape keys",
                        quoted(&input.mesh)
                    ),
                ));
            }
        }

        let deltas = if let Some(offsets) = input.offsets {
            let mut seen_vertices: BTreeSet<u32> = BTreeSet::new();
            let mut by_vertex: BTreeMap<u32, [f64; 3]> = BTreeMap::new();
            for (i, off) in offsets.iter().enumerate() {
                if off.vertex >= basis_count as u64 {
                    return Err(Error::new(
                        Code::ShapekeyVertexOutOfRange,
                        format!("/offsets/{i}/vertex"),
                        format!(
                            "vertex index {} is outside basis mesh {} ({basis_count} vertices)",
                            off.vertex,
                            quoted(&input.mesh)
                        ),
                    ));
                }
                if !off.delta.iter().all(|c| c.is_finite()) {
                    return Err(Error::new(
                        Code::ShapekeyValueNotFinite,
                        format!("/offsets/{i}/delta"),
                        "shape key delta must be finite",
                    ));
                }
                let idx = off.vertex as u32;
                if !seen_vertices.insert(idx) {
                    return Err(Error::new(
                        Code::InputInvalid,
                        format!("/offsets/{i}/vertex"),
                        format!("duplicate vertex index {idx} in offsets"),
                    ));
                }
                let norm = off.delta.map(normalize_zero);
                if !is_zero_delta(norm) {
                    by_vertex.insert(idx, norm);
                }
            }
            by_vertex
                .into_iter()
                .map(|(vertex, delta)| SparseDelta { vertex, delta })
                .collect::<Vec<_>>()
        } else {
            let target_id = input.target_mesh.as_deref().expect("checked above");
            let target_asset = load_mesh(scene, "/target_mesh", target_id)?;
            let target_hash = topology_sha256(target_asset);
            if target_asset.vertices.len() != basis_count || target_hash != basis_hash {
                return Err(Error::new(
                    Code::ShapekeyVertexCountMismatch,
                    "/target_mesh",
                    format!(
                        "target mesh {} topology or vertex count does not match basis mesh {}",
                        quoted(target_id),
                        quoted(&input.mesh)
                    ),
                ));
            }
            let mut out = Vec::new();
            for (idx, (b_pos, t_pos)) in basis_asset
                .vertices
                .values()
                .zip(target_asset.vertices.values())
                .enumerate()
            {
                let delta = [
                    normalize_zero(t_pos[0] - b_pos[0]),
                    normalize_zero(t_pos[1] - b_pos[1]),
                    normalize_zero(t_pos[2] - b_pos[2]),
                ];
                if !delta.iter().all(|c| c.is_finite()) {
                    return Err(Error::new(
                        Code::ShapekeyValueNotFinite,
                        "/target_mesh",
                        format!("non-finite delta computed at vertex {idx}"),
                    ));
                }
                if !is_zero_delta(delta) {
                    out.push(SparseDelta {
                        vertex: idx as u32,
                        delta,
                    });
                }
            }
            out
        };
        (basis_count_u32, basis_hash, deltas)
    };

    let bytes = encode_deltas(basis_count, &deltas)?;
    let asset_id = cx.add_asset(bytes.clone())?;
    let handle = ShapeKeyDeltaHandle::from_bytes(bytes)?;
    debug_assert_eq!(handle.id(), asset_id);
    let delta_count = deltas.len() as u32;

    let scene = cx.scene_mut();
    let entry = scene
        .shape_keys
        .entry(input.mesh.clone())
        .or_insert_with(|| MeshShapeKeys {
            basis_vertex_count: basis_count,
            topology_sha256: basis_hash.clone(),
            keys: BTreeMap::new(),
        });
    entry.keys.insert(
        input.key.clone(),
        ShapeKey {
            asset: handle,
            delta_count,
            value: normalize_zero(value),
            min: normalize_zero(min),
            max: normalize_zero(max),
            muted,
        },
    );

    Ok(CreateResult {
        mesh: input.mesh,
        key: input.key,
        asset: asset_id.to_string(),
        delta_count,
        topology_sha256: basis_hash,
    })
}

// ---- shapekey.set ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetInput {
    /// Existing mesh asset ID.
    mesh: String,
    /// Existing shape key name on the mesh.
    key: String,
    /// New resting blend weight.
    value: Option<f64>,
    /// New minimum allowed weight (within [-10.0, 10.0]).
    min: Option<f64>,
    /// New maximum allowed weight (within [-10.0, 10.0]).
    max: Option<f64>,
    /// When true, exclude this key from evaluation.
    muted: Option<bool>,
}

#[derive(Serialize, JsonSchema)]
struct SetResult {
    /// Mesh asset ID.
    mesh: String,
    /// Shape key name.
    key: String,
    /// Updated blend weight.
    value: f64,
    /// Updated minimum bound.
    min: f64,
    /// Updated maximum bound.
    max: f64,
    /// Updated muted flag.
    muted: bool,
}

fn set(cx: &mut EditContext, input: SetInput) -> Result<SetResult> {
    let (new_value, new_min, new_max, new_muted) = {
        let scene = cx.scene();
        let basis = load_mesh(scene, "/mesh", &input.mesh)?;
        let mesh_keys = scene
            .shape_keys
            .get(&input.mesh)
            .ok_or_else(|| key_not_found(&input.mesh, &input.key))?;
        check_not_stale(&input.mesh, basis, mesh_keys)?;
        let key = mesh_keys
            .keys
            .get(&input.key)
            .ok_or_else(|| key_not_found(&input.mesh, &input.key))?;
        let new_min = input.min.unwrap_or(key.min);
        let new_max = input.max.unwrap_or(key.max);
        let new_value = input.value.unwrap_or(key.value);
        let new_muted = input.muted.unwrap_or(key.muted);
        check_value_and_range(new_value, new_min, new_max)?;
        (
            normalize_zero(new_value),
            normalize_zero(new_min),
            normalize_zero(new_max),
            new_muted,
        )
    };
    let scene = cx.scene_mut();
    let key = scene
        .shape_keys
        .get_mut(&input.mesh)
        .expect("checked")
        .keys
        .get_mut(&input.key)
        .expect("checked");
    key.value = new_value;
    key.min = new_min;
    key.max = new_max;
    key.muted = new_muted;
    Ok(SetResult {
        mesh: input.mesh,
        key: input.key,
        value: new_value,
        min: new_min,
        max: new_max,
        muted: new_muted,
    })
}

// ---- shapekey.remove ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RemoveInput {
    /// Existing mesh asset ID.
    mesh: String,
    /// Existing shape key name to remove.
    key: String,
}

#[derive(Serialize, JsonSchema)]
struct RemoveResult {
    /// Mesh asset ID.
    mesh: String,
    /// Removed shape key name.
    key: String,
}

fn find_key_referrers(scene: &Scene, target_ptr: &str) -> BTreeSet<String> {
    let mut users = BTreeSet::new();
    for (action_id, action) in &scene.actions {
        if action.channels.contains_key(target_ptr) {
            users.insert(format!("action/{action_id}"));
        }
    }
    for (driver_ptr, driver) in &scene.drivers {
        if driver_ptr == target_ptr || driver.variables.values().any(|p| p == target_ptr) {
            users.insert(format!("driver/{driver_ptr}"));
        }
    }
    users
}

fn remove(cx: &mut EditContext, input: RemoveInput) -> Result<RemoveResult> {
    let target_ptr = format!("/shape_keys/{}/keys/{}/value", input.mesh, input.key);
    {
        let scene = cx.scene();
        if !scene.mesh_assets.contains_key(&input.mesh) {
            return Err(mesh_not_found("/mesh", &input.mesh));
        }
        let exists = scene
            .shape_keys
            .get(&input.mesh)
            .is_some_and(|m| m.keys.contains_key(&input.key));
        if !exists {
            return Err(key_not_found(&input.mesh, &input.key));
        }
        let users = find_key_referrers(scene, &target_ptr);
        if !users.is_empty() {
            let mut message = format!(
                "shape key {} on mesh {} is used",
                quoted(&input.key),
                quoted(&input.mesh)
            );
            if let Some(first) = users.first() {
                message = format!("{message} by {first}");
            }
            if users.len() > 1 {
                message = format!("{message} and {} more", users.len() - 1);
            }
            let details = Map::from_iter([("referenced_by".into(), users.into_iter().collect())]);
            return Err(Error::new(Code::SceneInUse, "/key", message)
                .hint("first remove the referencing action channels or drivers in details.referenced_by")
                .details(details));
        }
    }

    let scene = cx.scene_mut();
    let mesh_keys = scene.shape_keys.get_mut(&input.mesh).expect("checked");
    mesh_keys.keys.remove(&input.key);
    let empty = mesh_keys.keys.is_empty();
    if empty {
        scene.shape_keys.remove(&input.mesh);
    }
    Ok(RemoveResult {
        mesh: input.mesh,
        key: input.key,
    })
}

// ---- shapekey.query ----

fn default_limit() -> usize {
    DEFAULT_QUERY_LIMIT
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct QueryInput {
    /// Existing mesh asset ID.
    mesh: String,
    /// Optional vertex index (sorted vertex ID order) to return blended position for.
    vertex: Option<u64>,
    /// When true and vertex is omitted, return blended positions for all vertices.
    #[serde(default)]
    include_vertices: bool,
    /// Optional action ID to evaluate before drivers.
    action: Option<String>,
    /// Optional evaluation time in seconds (defaults to scene time_seconds).
    time: Option<f64>,
    /// Zero-based offset for key pagination. The default is 0.
    #[serde(default)]
    offset: usize,
    /// Maximum keys per page (1 to 1000). The default is 100.
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 1000))]
    limit: usize,
}

#[derive(Serialize, JsonSchema)]
struct QueryKeyRow {
    key: String,
    asset: String,
    delta_count: u32,
    value: f64,
    effective_value: f64,
    min: f64,
    max: f64,
    muted: bool,
}

#[derive(Serialize, JsonSchema)]
struct QueryVertexRow {
    vertex: u32,
    vertex_id: String,
    position: [f64; 3],
}

#[derive(Serialize, JsonSchema)]
struct QueryResult {
    mesh: String,
    basis_vertex_count: usize,
    topology_sha256: String,
    keys: Vec<QueryKeyRow>,
    total: usize,
    next_offset: Option<usize>,
    vertices: Vec<QueryVertexRow>,
}

fn query(cx: &mut QueryContext, input: QueryInput) -> Result<QueryResult> {
    if !(1..=MAX_QUERY_LIMIT).contains(&input.limit) {
        return Err(Error::new(
            Code::InputInvalid,
            "/limit",
            format!("limit must be between 1 and {MAX_QUERY_LIMIT}"),
        ));
    }
    let scene = cx.scene()?;
    let basis = load_mesh(scene, "/mesh", &input.mesh)?;
    let basis_count = basis.vertices.len();
    let topo_hash = topology_sha256(basis);

    if let Some(v) = input.vertex {
        if v >= basis_count as u64 {
            return Err(Error::new(
                Code::ShapekeyVertexOutOfRange,
                "/vertex",
                format!(
                    "vertex index {v} is outside mesh {} ({basis_count} vertices)",
                    quoted(&input.mesh)
                ),
            ));
        }
    }

    let mesh_keys = scene.shape_keys.get(&input.mesh);
    if let Some(mk) = mesh_keys {
        check_not_stale(&input.mesh, basis, mk)?;
    }

    let eval_time = input.time.unwrap_or(scene.time_seconds);
    let sampled = if input.action.is_some()
        || input.time.is_some()
        || has_shapekey_driver(scene, Some(&input.mesh))
    {
        Some(sample_scene(scene, input.action.as_deref(), eval_time)?)
    } else {
        None
    };

    let mut all_keys = Vec::new();
    if let Some(mk) = mesh_keys {
        for (key_name, key) in &mk.keys {
            let eff = effective_weight(key_name, &input.mesh, key, sampled.as_ref())?;
            all_keys.push(QueryKeyRow {
                key: key_name.clone(),
                asset: key.asset.id().to_string(),
                delta_count: key.delta_count,
                value: key.value,
                effective_value: eff,
                min: key.min,
                max: key.max,
                muted: key.muted,
            });
        }
    }

    let total = all_keys.len();
    let start = input.offset.min(total);
    let end = start.saturating_add(input.limit).min(total);
    let keys = all_keys.into_iter().skip(start).take(end - start).collect();
    let next_offset = (end < total).then_some(end);

    let vertices = if input.vertex.is_some() || input.include_vertices {
        let blended = match mesh_keys {
            Some(mk) => apply_weights_to_positions(&input.mesh, basis, mk, sampled.as_ref())?,
            None => None,
        };
        let mut rows = Vec::new();
        if let Some(target_idx) = input.vertex {
            let idx = target_idx as usize;
            let (vid, base_pos) = basis.vertices.iter().nth(idx).expect("bounds checked");
            let position = blended.as_ref().map_or(*base_pos, |p| p[idx]);
            rows.push(QueryVertexRow {
                vertex: idx as u32,
                vertex_id: vid.clone(),
                position,
            });
        } else {
            for (idx, (vid, base_pos)) in basis.vertices.iter().enumerate() {
                let position = blended.as_ref().map_or(*base_pos, |p| p[idx]);
                rows.push(QueryVertexRow {
                    vertex: idx as u32,
                    vertex_id: vid.clone(),
                    position,
                });
            }
        }
        rows
    } else {
        Vec::new()
    };

    Ok(QueryResult {
        mesh: input.mesh,
        basis_vertex_count: basis_count,
        topology_sha256: topo_hash,
        keys,
        total,
        next_offset,
        vertices,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use formora_core::mesh::Triangle;
    use formora_core::operation::Project;

    fn sample_tri(z2: f64) -> MeshAsset {
        MeshAsset {
            vertices: BTreeMap::from([
                ("v0".into(), [0.0, 0.0, 0.0]),
                ("v1".into(), [1.0, 0.0, 0.0]),
                ("v2".into(), [0.0, 1.0, z2]),
            ]),
            triangles: BTreeMap::from([(
                "t0".into(),
                Triangle {
                    vertices: ["v0".into(), "v1".into(), "v2".into()],
                    uv_layers: BTreeMap::new(),
                    corner_normals: None,
                    corner_colors: None,
                    material_slot: None,
                },
            )]),
            ..MeshAsset::default()
        }
    }

    fn test_registry() -> Registry {
        let mut r = Registry::new();
        formora_core::operations::register(&mut r).unwrap();
        crate::operations::register(&mut r).unwrap();
        r
    }

    #[test]
    fn skinning_registered_before_shapekey_still_runs_after_shapekey() {
        fn rot90z(_scene: &Scene, evaluated: &mut EvaluatedScene) -> Result<()> {
            for mesh in evaluated.meshes.values_mut() {
                let asset = mesh.mesh.make_mut()?;
                for pos in asset.vertices.values_mut() {
                    let [x, y, z] = *pos;
                    *pos = [-y, x, z];
                }
            }
            Ok(())
        }
        let mut r = Registry::new();
        // Deliberately add Skinning BEFORE ShapeKey.
        r.add_evaluator(Evaluator {
            stage: Stage::Skinning,
            name: "test_rot90z",
            run: rot90z,
        })
        .unwrap();
        crate::operations::register(&mut r).unwrap();

        let mut scene = Scene::default();
        scene.mesh_assets.insert("m".into(), sample_tri(0.0).into());
        scene = r
            .run(
                "shapekey.create",
                json!({
                    "mesh": "m",
                    "key": "stretch",
                    "value": 1.0,
                    "offsets": [{"vertex": 1, "delta": [0.02, 0.0, 0.0]}]
                }),
                Some(Project::of(&scene)),
            )
            .unwrap()
            .scene
            .unwrap();
        let eval = r.evaluate(&scene).unwrap();
        let v1 = eval.meshes["m"].mesh.get().unwrap().vertices["v1"];
        // (1.02, 0, 0) rotated +90 deg around +Z -> (0, 1.02, 0).
        assert!((v1[0] - 0.0).abs() < 1e-6);
        assert!((v1[1] - 1.02).abs() < 1e-6);
        assert!((v1[2] - 0.0).abs() < 1e-6);
    }

    #[test]
    fn create_validation_and_query_include_vertices_and_clamping() {
        let r = test_registry();
        let mut s = Scene::default();
        s.mesh_assets.insert("m".into(), sample_tri(0.0).into());

        // Both offsets & target_mesh rejected.
        assert_eq!(
            r.run(
                "shapekey.create",
                json!({"mesh": "m", "key": "k", "offsets": [], "target_mesh": "m"}),
                Some(Project::of(&s))
            )
            .unwrap_err()
            .code,
            Code::InputInvalid
        );
        // Neither offsets & target_mesh rejected.
        assert_eq!(
            r.run(
                "shapekey.create",
                json!({"mesh": "m", "key": "k"}),
                Some(Project::of(&s))
            )
            .unwrap_err()
            .code,
            Code::InputInvalid
        );
        // Duplicate vertex index in offsets rejected.
        assert_eq!(
            r.run(
                "shapekey.create",
                json!({
                    "mesh": "m",
                    "key": "k",
                    "offsets": [
                        {"vertex": 0, "delta": [0.1, 0.0, 0.0]},
                        {"vertex": 0, "delta": [0.2, 0.0, 0.0]}
                    ]
                }),
                Some(Project::of(&s))
            )
            .unwrap_err()
            .code,
            Code::InputInvalid
        );
        // Missing mesh rejected.
        assert_eq!(
            r.run(
                "shapekey.create",
                json!({"mesh": "missing", "key": "k", "offsets": []}),
                Some(Project::of(&s))
            )
            .unwrap_err()
            .code,
            Code::MeshNotFound
        );
        // Zero-only offsets produce delta_count == 0.
        let zero_out = r
            .run(
                "shapekey.create",
                json!({"mesh": "m", "key": "zero", "offsets": [{"vertex": 0, "delta": [0.0, -0.0, 0.0]}]}),
                Some(Project::of(&s)),
            )
            .unwrap();
        assert_eq!(zero_out.result["delta_count"], 0);
        s = zero_out.scene.unwrap();

        // include_vertices returns all 3 vertices.
        let q = r
            .run(
                "shapekey.query",
                json!({"mesh": "m", "include_vertices": true}),
                Some(Project::of(&s)),
            )
            .unwrap();
        assert_eq!(q.result["vertices"].as_array().unwrap().len(), 3);

        // Same vertex count, different winding/topology -> vertex_count_mismatch.
        let mut flipped = sample_tri(0.0);
        flipped.triangles.get_mut("t0").unwrap().vertices = ["v0".into(), "v2".into(), "v1".into()];
        s.mesh_assets.insert("flipped".into(), flipped.into());
        assert_eq!(
            r.run(
                "shapekey.create",
                json!({"mesh": "m", "key": "bad", "target_mesh": "flipped"}),
                Some(Project::of(&s))
            )
            .unwrap_err()
            .code,
            Code::ShapekeyVertexCountMismatch
        );

        // Evaluator rejects stale topology with shapekey.stale.
        s = r
            .run(
                "shapekey.create",
                json!({"mesh": "m", "key": "up", "value": 1.0, "offsets": [{"vertex": 2, "delta": [0.0, 0.0, 0.1]}]}),
                Some(Project::of(&s)),
            )
            .unwrap()
            .scene
            .unwrap();
        s.mesh_assets.insert("m".into(), sample_tri(0.0).into());
        s.mesh_assets
            .get_mut("m")
            .unwrap()
            .make_mut()
            .unwrap()
            .vertices
            .insert("v3".into(), [1.0, 1.0, 0.0]);
        assert_eq!(r.evaluate(&s).unwrap_err().code, Code::ShapekeyStale);
    }

    #[test]
    fn covers_driver_eval_overflow_mismatched_basis_and_query_remove_errors() {
        let r = test_registry();
        let mut s = Scene::default();
        s.mesh_assets.insert("m".into(), sample_tri(0.0).into());
        s = r
            .run(
                "shapekey.create",
                json!({
                    "mesh": "m",
                    "key": "big",
                    "min": 0.0,
                    "max": 2.0,
                    "value": 2.0,
                    "offsets": [{"vertex": 2, "delta": [0.0, 0.0, 1e308]}]
                }),
                Some(Project::of(&s)),
            )
            .unwrap()
            .scene
            .unwrap();
        // Overflow in weight * delta -> shapekey.value_not_finite.
        assert_eq!(
            r.evaluate(&s).unwrap_err().code,
            Code::ShapekeyValueNotFinite
        );

        // Non-finite sampled weight -> shapekey.value_not_finite.
        let mk = &s.shape_keys["m"];
        let bad_sampled = BTreeMap::from([("/shape_keys/m/keys/big/value".into(), f64::NAN)]);
        assert_eq!(
            effective_weight("big", "m", &mk.keys["big"], Some(&bad_sampled))
                .unwrap_err()
                .code,
            Code::ShapekeyValueNotFinite
        );

        // Mismatched basis vertex count inside delta asset -> shapekey.stale.
        let wrong_handle = ShapeKeyDeltaHandle::from_data(
            5,
            &[SparseDelta {
                vertex: 0,
                delta: [0.0, 0.0, 0.1],
            }],
        )
        .unwrap();
        let mut wrong_mk = mk.clone();
        wrong_mk.keys.get_mut("big").unwrap().asset = wrong_handle;
        let tri = sample_tri(0.0);
        assert_eq!(
            apply_weights_to_positions("m", &tri, &wrong_mk, None)
                .unwrap_err()
                .code,
            Code::ShapekeyStale
        );

        // Driver targeting shape key runs in evaluate_scene, and non-shapekey driver is ignored.
        s = r
            .run(
                "shapekey.set",
                json!({"mesh": "m", "key": "big", "value": 0.0, "max": 1.0}),
                Some(Project::of(&s)),
            )
            .unwrap()
            .scene
            .unwrap();
        s = r
            .run(
                "shapekey.create",
                json!({"mesh": "m", "key": "drv", "offsets": [{"vertex": 0, "delta": [0.0, 0.0, 0.5]}]}),
                Some(Project::of(&s)),
            )
            .unwrap()
            .scene
            .unwrap();
        s = r
            .run(
                "scene.create",
                json!({"id": "c", "kind": "cube"}),
                Some(Project::of(&s)),
            )
            .unwrap()
            .scene
            .unwrap();
        s = r
            .run(
                "anim.driver_set",
                json!({
                    "target": "/entities/c/translation/0",
                    "expression": "0.25",
                    "variables": {}
                }),
                Some(Project::of(&s)),
            )
            .unwrap()
            .scene
            .unwrap();
        assert!(!has_shapekey_driver(&s, None));
        s = r
            .run(
                "anim.driver_set",
                json!({
                    "target": "/shape_keys/m/keys/drv/value",
                    "expression": "0.5",
                    "variables": {}
                }),
                Some(Project::of(&s)),
            )
            .unwrap()
            .scene
            .unwrap();
        assert!(has_shapekey_driver(&s, Some("m")));
        let ev = r.evaluate(&s).unwrap();
        assert!((ev.meshes["m"].mesh.get().unwrap().vertices["v0"][2] - 0.25).abs() < 1e-9);

        // Action channel referencing key blocks remove with scene.in_use (multiple referrers).
        s = r
            .run(
                "anim.action_create",
                json!({"action": "a", "fps": 30, "start": 0, "end": 1}),
                Some(Project::of(&s)),
            )
            .unwrap()
            .scene
            .unwrap();
        s = r
            .run(
                "anim.key_set",
                json!({
                    "action": "a",
                    "target": "/shape_keys/m/keys/drv/value",
                    "keys": [{"time": 0.0, "value": 0.0}]
                }),
                Some(Project::of(&s)),
            )
            .unwrap()
            .scene
            .unwrap();
        let rm_err = r
            .run(
                "shapekey.remove",
                json!({"mesh": "m", "key": "drv"}),
                Some(Project::of(&s)),
            )
            .unwrap_err();
        assert_eq!(rm_err.code, Code::SceneInUse);
        assert!(rm_err.message.contains("more"));

        // remove on missing mesh -> mesh.not_found.
        assert_eq!(
            r.run(
                "shapekey.remove",
                json!({"mesh": "missing", "key": "drv"}),
                Some(Project::of(&s)),
            )
            .unwrap_err()
            .code,
            Code::MeshNotFound
        );
        // query with invalid limit / vertex out of range.
        assert_eq!(
            r.run(
                "shapekey.query",
                json!({"mesh": "m", "limit": 0}),
                Some(Project::of(&s)),
            )
            .unwrap_err()
            .code,
            Code::InputInvalid
        );
        assert_eq!(
            r.run(
                "shapekey.query",
                json!({"mesh": "m", "vertex": 9}),
                Some(Project::of(&s)),
            )
            .unwrap_err()
            .code,
            Code::ShapekeyVertexOutOfRange
        );
        // query on missing mesh, missing action, and mesh without shape keys (include_vertices: true).
        assert_eq!(
            r.run(
                "shapekey.query",
                json!({"mesh": "missing"}),
                Some(Project::of(&s)),
            )
            .unwrap_err()
            .code,
            Code::MeshNotFound
        );
        assert_eq!(
            r.run(
                "shapekey.query",
                json!({"mesh": "m", "action": "missing"}),
                Some(Project::of(&s)),
            )
            .unwrap_err()
            .code,
            Code::AnimActionNotFound
        );
        s.mesh_assets.insert("plain".into(), sample_tri(0.0).into());
        let plain_q = r
            .run(
                "shapekey.query",
                json!({"mesh": "plain", "include_vertices": true}),
                Some(Project::of(&s)),
            )
            .unwrap();
        assert_eq!(plain_q.result["vertices"].as_array().unwrap().len(), 3);
        // Missing target_mesh on create and missing mesh on set.
        assert_eq!(
            r.run(
                "shapekey.create",
                json!({"mesh": "plain", "key": "k", "target_mesh": "nope"}),
                Some(Project::of(&s)),
            )
            .unwrap_err()
            .code,
            Code::MeshNotFound
        );
        assert_eq!(
            r.run(
                "shapekey.set",
                json!({"mesh": "nope", "key": "k", "value": 0.5}),
                Some(Project::of(&s)),
            )
            .unwrap_err()
            .code,
            Code::MeshNotFound
        );
        // evaluate_scene skips meshes absent from evaluated.meshes cleanly.
        let mut empty_eval = EvaluatedScene {
            elements: BTreeMap::new(),
            meshes: BTreeMap::new(),
            materials: BTreeMap::new(),
            material_graphs: BTreeMap::new(),
            lights: BTreeMap::new(),
            environment: None,
            environment_image: None,
            lightmaps: BTreeMap::new(),
            textures: BTreeMap::new(),
            render_settings: None,
            camera_lens: BTreeMap::new(),
            sky: None,
            wetness: 0.0,
            active_camera: None,
            annotations: Vec::new(),
            volumes: BTreeMap::new(),
            particles: BTreeMap::new(),
            strokes: BTreeMap::new(),
        };
        assert!(evaluate_scene(&s, &mut empty_eval).is_ok());
    }
}
