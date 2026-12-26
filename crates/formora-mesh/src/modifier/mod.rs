//! Non-destructive modifier stack evaluation, caching, evaluator hook, and operations.
//! See `docs/modifiers.md`.
pub mod array;
pub mod decimate;
pub mod displace;
pub mod mirror;
pub mod remesh;
pub mod shrinkwrap;
pub mod solidify;
pub mod subdivision;
pub mod triangulate;
pub mod weld;

use crate::boolean::{self, Mode as BooleanMode};
use crate::triangulate as tri_mesh;
use formora_core::error::{Code, Error, quoted};
use formora_core::evaluated::{EvaluatedMesh, EvaluatedScene, Evaluator, Stage};
use formora_core::mesh::MeshHandle;
use formora_core::mesh::topology::{Domain, Mesh};
use formora_core::modifier::{
    ArrayParams, BooleanModifierOp, BooleanParams, DecimateParams, DisplaceParams,
    MAX_EVALUATED_FACES, MAX_MODIFIERS_PER_ENTITY, MirrorParams, Modifier, ModifierKind,
    RemeshParams, ShrinkwrapParams, SolidifyParams, SubdivisionParams, TriangulateParams,
    WeldParams, topological_entity_order,
};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::project::AssetId;
use formora_core::scene::{EntityKind, Geometry, Scene, check_new_id};
use formora_core::transforms::world_matrices_validated;
use glam::{DMat4, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, OnceLock};

const MAX_CACHE_ENTRIES: usize = 64;

#[derive(Clone)]
struct CachedEval {
    mesh: Mesh,
    content_hash: String,
}

struct EvalCache {
    order: VecDeque<String>,
    entries: BTreeMap<String, CachedEval>,
}

impl EvalCache {
    fn new() -> Self {
        Self {
            order: VecDeque::new(),
            entries: BTreeMap::new(),
        }
    }

    fn get(&mut self, key: &str) -> Option<CachedEval> {
        let entry = self.entries.get(key)?.clone();
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
            self.order.push_back(key.to_owned());
        }
        Some(entry)
    }

    fn insert(&mut self, key: String, entry: CachedEval) {
        if let std::collections::btree_map::Entry::Occupied(mut e) = self.entries.entry(key.clone())
        {
            e.insert(entry);
            return;
        }
        while self.order.len() >= MAX_CACHE_ENTRIES {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, entry);
    }
}

fn cache() -> &'static Mutex<EvalCache> {
    static CACHE: OnceLock<Mutex<EvalCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(EvalCache::new()))
}

/// Returns the `Stage::Modifier` evaluator registered by `formora-mesh`.
pub fn evaluator() -> Evaluator {
    Evaluator {
        stage: Stage::Modifier,
        name: "modifier",
        run: evaluate_scene,
    }
}

/// Registers the `Stage::Modifier` evaluator and all six `modifier.*` operations.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    registry.add_evaluator(evaluator())?;

    let cube = json!({"mesh": "cube", "size": [2.0, 2.0, 2.0]});
    let add_sub = json!({
        "entity": "cube",
        "id": "m1",
        "type": "subdivision",
        "params": {"levels": 1}
    });

    for operation in [
        Operation::edit(
            "modifier.add",
            "Append a non-destructive modifier to a mesh entity's stack",
            op_add,
        )
        .example_after([("mesh.primitive_cube", cube.clone())], add_sub.clone()),
        Operation::edit(
            "modifier.set",
            "Update parameters or enabled state of a modifier on an entity",
            op_set,
        )
        .example_after(
            [
                ("mesh.primitive_cube", cube.clone()),
                ("modifier.add", add_sub.clone()),
            ],
            json!({"entity": "cube", "modifier": "m1", "params": {"levels": 2}}),
        ),
        Operation::edit(
            "modifier.move",
            "Reorder a modifier within an entity's stack",
            op_move,
        )
        .example_after(
            [
                ("mesh.primitive_cube", cube.clone()),
                ("modifier.add", add_sub.clone()),
                (
                    "modifier.add",
                    json!({"entity": "cube", "id": "m2", "type": "triangulate"}),
                ),
            ],
            json!({"entity": "cube", "modifier": "m2", "index": 0}),
        ),
        Operation::edit(
            "modifier.remove",
            "Remove a modifier from an entity's stack",
            op_remove,
        )
        .example_after(
            [
                ("mesh.primitive_cube", cube.clone()),
                ("modifier.add", add_sub.clone()),
            ],
            json!({"entity": "cube", "modifier": "m1"}),
        ),
        Operation::edit(
            "modifier.apply",
            "Bake modifier stack results back into the base mesh asset",
            op_apply,
        )
        .example_after(
            [
                ("mesh.primitive_cube", cube.clone()),
                ("modifier.add", add_sub.clone()),
            ],
            json!({"entity": "cube", "through": "m1"}),
        ),
        Operation::query(
            "modifier.evaluate",
            "Evaluate an entity's modifier stack without mutating the base mesh",
            op_evaluate,
        )
        .example_after(
            [("mesh.primitive_cube", cube), ("modifier.add", add_sub)],
            json!({"entity": "cube"}),
        ),
    ] {
        registry.add(operation)?;
    }

    Ok(())
}

// ---- Geometry helpers ----

fn mesh_from_geometry(scene: &Scene, geometry: &Geometry) -> Result<Mesh> {
    match geometry {
        Geometry::Asset { id } => {
            let handle = scene.mesh_assets.get(id).ok_or_else(|| {
                Error::new(
                    Code::MeshNotFound,
                    "/entity",
                    format!("mesh asset {} not found", quoted(id)),
                )
            })?;
            Ok(handle.topology()?.0.clone())
        }
        Geometry::Cube { size } => {
            let [hx, hy, hz] = size.map(|s| s * 0.5);
            let positions = [
                [-hx, -hy, -hz],
                [hx, -hy, -hz],
                [hx, hy, -hz],
                [-hx, hy, -hz],
                [-hx, -hy, hz],
                [hx, -hy, hz],
                [hx, hy, hz],
                [-hx, hy, hz],
            ];
            let faces = [
                [0u32, 3, 2, 1],
                [4, 5, 6, 7],
                [0, 1, 5, 4],
                [2, 3, 7, 6],
                [1, 2, 6, 5],
                [3, 0, 4, 7],
            ];
            Mesh::from_faces(&positions, &faces)
                .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))
        }
        Geometry::Plane { size } => {
            let [hx, hy] = size.map(|s| s * 0.5);
            let positions = [
                [-hx, -hy, 0.0],
                [hx, -hy, 0.0],
                [hx, hy, 0.0],
                [-hx, hy, 0.0],
            ];
            let faces = [[0u32, 1, 2, 3]];
            Mesh::from_faces(&positions, &faces)
                .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))
        }
    }
}

fn require_mesh_entity<'a>(
    scene: &'a Scene,
    entity_id: &str,
    path: &str,
    target_err: bool,
) -> Result<(&'a Geometry, Option<&'a str>)> {
    let Some(entity) = scene.entities.get(entity_id) else {
        let code = if target_err {
            Code::ModifierTargetNotFound
        } else {
            Code::EntityNotFound
        };
        return Err(Error::new(
            code,
            path,
            format!("entity {} does not exist", quoted(entity_id)),
        ));
    };
    match &entity.content {
        EntityKind::Mesh { geometry, material } => Ok((geometry, material.as_deref())),
        _ => {
            let code = if target_err {
                Code::ModifierTargetNotFound
            } else {
                Code::ModifierInvalidType
            };
            Err(Error::new(
                code,
                path,
                format!("entity {} does not hold mesh geometry", quoted(entity_id)),
            ))
        }
    }
}

fn mesh_content_hash(mesh: &Mesh) -> String {
    let bytes = mesh.encode();
    AssetId::of(&bytes).to_string()
}

fn mesh_bounds(mesh: &Mesh) -> Option<([f64; 3], [f64; 3], [f64; 3])> {
    let mut it = mesh.vertices();
    let first = it.next()?;
    let mut min_p = DVec3::from_array(mesh.position(first));
    let mut max_p = min_p;
    for v in it {
        let p = DVec3::from_array(mesh.position(v));
        min_p = min_p.min(p);
        max_p = max_p.max(p);
    }
    Some((
        min_p.to_array(),
        max_p.to_array(),
        (max_p - min_p).to_array(),
    ))
}

fn non_manifold_edge_count(mesh: &Mesh) -> usize {
    mesh.edges()
        .filter(|&e| mesh.edge_corners(e).len() > 2)
        .count()
}

fn closed_signed_volume(mesh: &Mesh) -> Option<f64> {
    if mesh.count(Domain::Face) == 0 {
        return None;
    }
    // Check closed manifoldness: every edge must have exactly 2 corners in opposite directions.
    for e in mesh.edges() {
        let corners = mesh.edge_corners(e);
        if corners.len() != 2 {
            return None;
        }
        let v0a = mesh.corner_vertex(corners[0]);
        let v0b = mesh.corner_vertex(corners[1]);
        if v0a == v0b {
            return None;
        }
    }
    let tri_out = tri_mesh(mesh);
    let mut vol6 = 0.0_f64;
    for t in &tri_out.triangles {
        let a = DVec3::from_array(mesh.position(mesh.corner_vertex(t[0])));
        let b = DVec3::from_array(mesh.position(mesh.corner_vertex(t[1])));
        let c = DVec3::from_array(mesh.position(mesh.corner_vertex(t[2])));
        vol6 += a.dot(b.cross(c));
    }
    Some((vol6 / 6.0).abs())
}

// ---- Core evaluation with caching ----

fn build_cache_key(
    base_hash: &str,
    entity_world: DMat4,
    enabled_mods: &[&Modifier],
    target_hashes: &BTreeMap<String, (String, DMat4)>,
) -> String {
    let mut buf = Vec::new();
    buf.extend_from_slice(base_hash.as_bytes());
    buf.push(0);
    for col in entity_world.to_cols_array() {
        buf.extend_from_slice(&col.to_le_bytes());
    }
    buf.push(0);
    let mods_json = serde_json::to_vec(enabled_mods).expect("modifiers serialize");
    buf.extend_from_slice(&mods_json);
    buf.push(0);
    for (target_id, (t_hash, t_world)) in target_hashes {
        buf.extend_from_slice(target_id.as_bytes());
        buf.push(b':');
        buf.extend_from_slice(t_hash.as_bytes());
        buf.push(b':');
        for col in t_world.to_cols_array() {
            buf.extend_from_slice(&col.to_le_bytes());
        }
        buf.push(0);
    }
    AssetId::of(&buf).to_string()
}

/// Returns transitive enabled-modifier dependencies of `root` in evaluation order, ending with `root`.
/// Fails with `modifier.cycle` if a cycle exists along the reachable subgraph.
fn dependency_order_for(scene: &Scene, root: &str) -> Result<Vec<String>> {
    fn dfs<'a>(
        scene: &'a Scene,
        node: &'a str,
        state: &mut BTreeMap<&'a str, u8>,
        out: &mut Vec<String>,
    ) -> Result<()> {
        match state.get(node).copied().unwrap_or(0) {
            2 => return Ok(()),
            1 => {
                return Err(Error::new(
                    Code::ModifierCycle,
                    "/params/target",
                    format!("modifier dependency cycle involving entity {node}"),
                ));
            }
            _ => {}
        }
        state.insert(node, 1);
        if let Some(stack) = scene.modifiers.get(node) {
            for m in stack {
                if !m.enabled {
                    continue;
                }
                if let Some(target) = m.target_entity() {
                    if target == node {
                        return Err(Error::new(
                            Code::ModifierCycle,
                            "/params/target",
                            format!("modifier on {node} cannot depend on itself"),
                        ));
                    }
                    if scene.modifiers.contains_key(target) {
                        dfs(scene, target, state, out)?;
                    }
                }
            }
        }
        state.insert(node, 2);
        out.push(node.to_owned());
        Ok(())
    }

    let mut state = BTreeMap::new();
    let mut order = Vec::new();
    dfs(scene, root, &mut state, &mut order)?;
    Ok(order)
}

fn is_mesh_shared(scene: &Scene, owner_entity: &str, mesh_id: &str) -> bool {
    scene.entities.iter().any(|(id, entity)| {
        id != owner_entity
            && matches!(
                &entity.content,
                EntityKind::Mesh {
                    geometry: Geometry::Asset { id: asset_id },
                    ..
                } if asset_id == mesh_id
            )
    })
}

fn allocate_unique_mesh_id(scene: &Scene, entity_id: &str) -> String {
    let truncate_prefix = |suffix_len: usize| -> String {
        let max_prefix = 128usize.saturating_sub(suffix_len);
        let mut end = entity_id.len().min(max_prefix);
        while end > 0 && !entity_id.is_char_boundary(end) {
            end -= 1;
        }
        entity_id[..end].to_owned()
    };
    let suffix = "_mesh";
    let candidate = format!("{}{suffix}", truncate_prefix(suffix.len()));
    if !scene.mesh_assets.contains_key(&candidate) {
        return candidate;
    }
    let mut n = 1usize;
    loop {
        let suf = format!("_mesh_{n}");
        let candidate = format!("{}{suf}", truncate_prefix(suf.len()));
        if !scene.mesh_assets.contains_key(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

fn evaluate_stack_for_entity(
    scene: &Scene,
    world_mats: &BTreeMap<String, DMat4>,
    entity_id: &str,
    limit: Option<usize>,
    evaluated_map: &mut BTreeMap<String, CachedEval>,
) -> Result<(CachedEval, bool)> {
    let (geometry, _) = require_mesh_entity(scene, entity_id, "/entity", false)?;
    let base_mesh = mesh_from_geometry(scene, geometry)?;
    let base_hash = mesh_content_hash(&base_mesh);

    let stack = scene
        .modifiers
        .get(entity_id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let slice = match limit {
        Some(n) => &stack[..n.min(stack.len())],
        None => stack,
    };
    let enabled_mods: Vec<&Modifier> = slice.iter().filter(|m| m.enabled).collect();
    if enabled_mods.is_empty() {
        let out = CachedEval {
            mesh: base_mesh,
            content_hash: base_hash,
        };
        evaluated_map.insert(entity_id.to_owned(), out.clone());
        return Ok((out, false));
    }

    let entity_world = world_mats
        .get(entity_id)
        .copied()
        .unwrap_or(DMat4::IDENTITY);
    let mut target_hashes: BTreeMap<String, (String, DMat4)> = BTreeMap::new();
    for m in &enabled_mods {
        if let Some(target_id) = m.target_entity() {
            if !evaluated_map.contains_key(target_id) {
                let (t_geo, _) = require_mesh_entity(scene, target_id, "/params/target", true)?;
                let t_mesh = mesh_from_geometry(scene, t_geo)?;
                let t_hash = mesh_content_hash(&t_mesh);
                evaluated_map.insert(
                    target_id.to_owned(),
                    CachedEval {
                        mesh: t_mesh,
                        content_hash: t_hash,
                    },
                );
            }
            let t_eval = &evaluated_map[target_id];
            let t_world = world_mats
                .get(target_id)
                .copied()
                .unwrap_or(DMat4::IDENTITY);
            target_hashes.insert(target_id.to_owned(), (t_eval.content_hash.clone(), t_world));
        }
    }

    let key = build_cache_key(&base_hash, entity_world, &enabled_mods, &target_hashes);
    if let Some(cached) = cache().lock().expect("modifier cache").get(&key) {
        evaluated_map.insert(entity_id.to_owned(), cached.clone());
        return Ok((cached, true));
    }

    let mut current = base_mesh;
    for m in enabled_mods {
        current = match &m.kind {
            ModifierKind::Mirror(p) => mirror::apply(&current, p)?,
            ModifierKind::Array(p) => array::apply(&current, p)?,
            ModifierKind::Solidify(p) => solidify::apply(&current, p)?,
            ModifierKind::Subdivision(p) => subdivision::apply(&current, p)?,
            ModifierKind::Decimate(p) => decimate::apply(&current, p)?,
            ModifierKind::Remesh(p) => remesh::apply(&current, p)?,
            ModifierKind::Shrinkwrap(p) => {
                let target_eval = &evaluated_map[&p.target];
                let t_world = world_mats
                    .get(&p.target)
                    .copied()
                    .unwrap_or(DMat4::IDENTITY);
                shrinkwrap::apply(&current, entity_world, &target_eval.mesh, t_world, p)?
            }
            ModifierKind::Displace(p) => displace::apply(&current, p)?,
            ModifierKind::Boolean(p) => {
                let inv_entity = entity_world.inverse();
                if !inv_entity.is_finite() {
                    return Err(Error::new(
                        Code::ModifierInvalidParameter,
                        "/entity",
                        "entity transform is singular and cannot be inverted for boolean modifier",
                    ));
                }
                let target_eval = &evaluated_map[&p.target];
                let t_world = world_mats
                    .get(&p.target)
                    .copied()
                    .unwrap_or(DMat4::IDENTITY);
                let tool_to_target = inv_entity * t_world;
                let mode = match p.operation {
                    BooleanModifierOp::Union => BooleanMode::Union,
                    BooleanModifierOp::Difference => BooleanMode::Difference,
                    BooleanModifierOp::Intersect => BooleanMode::Intersect,
                };
                let res = boolean::boolean_with_transforms(
                    &current,
                    &target_eval.mesh,
                    mode,
                    Some(tool_to_target),
                )?;
                res.mesh
            }
            ModifierKind::Triangulate(p) => triangulate::apply(&current, p)?,
            ModifierKind::Weld(p) => weld::apply(&current, p)?,
        };
        if current.count(Domain::Face) > MAX_EVALUATED_FACES {
            return Err(Error::new(
                Code::ModifierLimitExceeded,
                "/entity",
                format!(
                    "modifier {} produced {} faces, exceeding limit of {MAX_EVALUATED_FACES}",
                    quoted(&m.id),
                    current.count(Domain::Face)
                ),
            ));
        }
    }

    let content_hash = mesh_content_hash(&current);
    let result = CachedEval {
        mesh: current,
        content_hash,
    };
    cache()
        .lock()
        .expect("modifier cache")
        .insert(key, result.clone());
    evaluated_map.insert(entity_id.to_owned(), result.clone());
    Ok((result, false))
}

fn synthetic_mesh_key(evaluated: &EvaluatedScene, entity_id: &str) -> String {
    let base = format!("__mod_{entity_id}");
    if !evaluated.meshes.contains_key(&base) {
        return base;
    }
    let mut n = 1usize;
    loop {
        let candidate = format!("{base}_{n}");
        if !evaluated.meshes.contains_key(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// `Stage::Modifier` evaluator: evaluates all modifier stacks into synthetic mesh entries
/// on `evaluated` without modifying the authored scene or base mesh assets.
fn evaluate_scene(scene: &Scene, evaluated: &mut EvaluatedScene) -> Result<()> {
    if scene.modifiers.is_empty() {
        return Ok(());
    }
    let order = topological_entity_order(scene)?;
    let world_mats =
        world_matrices_validated(scene).map_err(|e| Error::new(Code::SceneInvalid, "", e.0))?;
    let mut evaluated_map: BTreeMap<String, CachedEval> = BTreeMap::new();

    for entity_id in order {
        let Some(stack) = scene.modifiers.get(&entity_id) else {
            continue;
        };
        if !stack.iter().any(|m| m.enabled) {
            continue;
        }
        let (res, _) =
            evaluate_stack_for_entity(scene, &world_mats, &entity_id, None, &mut evaluated_map)?;
        let synth_key = synthetic_mesh_key(evaluated, &entity_id);
        evaluated.meshes.insert(
            synth_key.clone(),
            EvaluatedMesh {
                mesh: MeshHandle::from_topology(res.mesh, None),
                previous_positions: None,
            },
        );
        for element in evaluated.elements.values_mut() {
            if element.entity == entity_id {
                if let EntityKind::Mesh { geometry, .. } = &mut element.content {
                    *geometry = Geometry::Asset {
                        id: synth_key.clone(),
                    };
                }
            }
        }
    }
    Ok(())
}

// ---- Parameter parsing ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ModifierTypeArg {
    Mirror,
    Array,
    Solidify,
    Subdivision,
    Decimate,
    Remesh,
    Shrinkwrap,
    Displace,
    Boolean,
    Triangulate,
    Weld,
}

fn parse_kind(kind: ModifierTypeArg, params: &JsonValue) -> Result<ModifierKind> {
    if !params.is_object() {
        return Err(Error::new(
            Code::ModifierInvalidParameter,
            "/params",
            "params must be a JSON object",
        ));
    }
    let bad = |e: serde_json::Error| {
        Error::new(
            Code::ModifierInvalidParameter,
            "/params",
            format!("invalid modifier parameters: {e}"),
        )
    };
    let parsed = match kind {
        ModifierTypeArg::Mirror => ModifierKind::Mirror(
            serde_json::from_value::<MirrorParams>(params.clone()).map_err(bad)?,
        ),
        ModifierTypeArg::Array => {
            ModifierKind::Array(serde_json::from_value::<ArrayParams>(params.clone()).map_err(bad)?)
        }
        ModifierTypeArg::Solidify => ModifierKind::Solidify(
            serde_json::from_value::<SolidifyParams>(params.clone()).map_err(bad)?,
        ),
        ModifierTypeArg::Subdivision => ModifierKind::Subdivision(
            serde_json::from_value::<SubdivisionParams>(params.clone()).map_err(bad)?,
        ),
        ModifierTypeArg::Decimate => ModifierKind::Decimate(
            serde_json::from_value::<DecimateParams>(params.clone()).map_err(bad)?,
        ),
        ModifierTypeArg::Remesh => ModifierKind::Remesh(
            serde_json::from_value::<RemeshParams>(params.clone()).map_err(bad)?,
        ),
        ModifierTypeArg::Shrinkwrap => ModifierKind::Shrinkwrap(
            serde_json::from_value::<ShrinkwrapParams>(params.clone()).map_err(bad)?,
        ),
        ModifierTypeArg::Displace => ModifierKind::Displace(
            serde_json::from_value::<DisplaceParams>(params.clone()).map_err(bad)?,
        ),
        ModifierTypeArg::Boolean => ModifierKind::Boolean(
            serde_json::from_value::<BooleanParams>(params.clone()).map_err(bad)?,
        ),
        ModifierTypeArg::Triangulate => ModifierKind::Triangulate(
            serde_json::from_value::<TriangulateParams>(params.clone()).map_err(bad)?,
        ),
        ModifierTypeArg::Weld => {
            ModifierKind::Weld(serde_json::from_value::<WeldParams>(params.clone()).map_err(bad)?)
        }
    };
    parsed.validate_params("/params")?;
    Ok(parsed)
}

fn kind_type_arg(kind: &ModifierKind) -> ModifierTypeArg {
    match kind {
        ModifierKind::Mirror(_) => ModifierTypeArg::Mirror,
        ModifierKind::Array(_) => ModifierTypeArg::Array,
        ModifierKind::Solidify(_) => ModifierTypeArg::Solidify,
        ModifierKind::Subdivision(_) => ModifierTypeArg::Subdivision,
        ModifierKind::Decimate(_) => ModifierTypeArg::Decimate,
        ModifierKind::Remesh(_) => ModifierTypeArg::Remesh,
        ModifierKind::Shrinkwrap(_) => ModifierTypeArg::Shrinkwrap,
        ModifierKind::Displace(_) => ModifierTypeArg::Displace,
        ModifierKind::Boolean(_) => ModifierTypeArg::Boolean,
        ModifierKind::Triangulate(_) => ModifierTypeArg::Triangulate,
        ModifierKind::Weld(_) => ModifierTypeArg::Weld,
    }
}

fn kind_params_value(kind: &ModifierKind) -> JsonValue {
    let val = serde_json::to_value(kind).expect("modifier kind serializes");
    val.get("params").cloned().unwrap_or_else(|| json!({}))
}

fn next_modifier_id(stack: &[Modifier]) -> String {
    let mut n = 1usize;
    loop {
        let candidate = format!("m{n}");
        if !stack.iter().any(|m| m.id == candidate) {
            return candidate;
        }
        n += 1;
    }
}

// ---- Operations ----

fn empty_object() -> JsonValue {
    json!({})
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AddInput {
    /// Mesh entity ID to attach the modifier to.
    entity: String,
    /// Modifier type.
    #[serde(rename = "type")]
    modifier_type: ModifierTypeArg,
    /// Modifier parameter object. Defaults to `{}`.
    #[serde(default = "empty_object")]
    params: JsonValue,
    /// Optional explicit modifier ID (1..=128 of A-Z a-z 0-9 _ -).
    id: Option<String>,
    /// Whether the modifier starts enabled. Defaults to `true`.
    #[serde(default = "default_true")]
    enabled: bool,
}

#[derive(Serialize, JsonSchema)]
struct AddResult {
    entity: String,
    modifier: String,
    #[serde(rename = "type")]
    modifier_type: String,
    index: usize,
}

fn op_add(cx: &mut EditContext, input: AddInput) -> Result<AddResult> {
    let scene = cx.scene();
    require_mesh_entity(scene, &input.entity, "/entity", false)?;

    let existing_len = scene.modifiers.get(&input.entity).map_or(0, Vec::len);
    if existing_len >= MAX_MODIFIERS_PER_ENTITY {
        return Err(Error::new(
            Code::ModifierLimitExceeded,
            "/entity",
            format!(
                "entity {} already has {MAX_MODIFIERS_PER_ENTITY} modifiers",
                quoted(&input.entity)
            ),
        ));
    }

    let kind = parse_kind(input.modifier_type, &input.params)?;
    if let Some(target) = kind.target_entity() {
        require_mesh_entity(scene, target, "/params/target", true)?;
    }

    let mod_id = match input.id {
        Some(id) => {
            check_new_id("/id", &id)?;
            if scene
                .modifiers
                .get(&input.entity)
                .is_some_and(|s| s.iter().any(|m| m.id == id))
            {
                return Err(Error::new(
                    Code::ModifierExists,
                    "/id",
                    format!(
                        "modifier {} already exists on {}",
                        quoted(&id),
                        quoted(&input.entity)
                    ),
                ));
            }
            id
        }
        None => {
            let stack = scene
                .modifiers
                .get(&input.entity)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            next_modifier_id(stack)
        }
    };

    let type_name = kind.type_name().to_owned();
    let modifier = Modifier {
        id: mod_id.clone(),
        enabled: input.enabled,
        kind,
    };

    let scene = cx.scene_mut();
    scene
        .modifiers
        .entry(input.entity.clone())
        .or_default()
        .push(modifier);
    if let Err(err) = topological_entity_order(scene) {
        if let Some(stack) = scene.modifiers.get_mut(&input.entity) {
            stack.pop();
            if stack.is_empty() {
                scene.modifiers.remove(&input.entity);
            }
        }
        return Err(err);
    }

    let index = scene.modifiers[&input.entity].len() - 1;
    Ok(AddResult {
        entity: input.entity,
        modifier: mod_id,
        modifier_type: type_name,
        index,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetInput {
    /// Mesh entity ID owning the modifier.
    entity: String,
    /// Modifier ID to update.
    modifier: String,
    /// Partial or full parameter object merged onto current parameters.
    params: Option<JsonValue>,
    /// New enabled state.
    enabled: Option<bool>,
}

#[derive(Serialize, JsonSchema)]
struct SetResult {
    entity: String,
    modifier: String,
    enabled: bool,
    params: JsonValue,
}

fn op_set(cx: &mut EditContext, input: SetInput) -> Result<SetResult> {
    if input.params.is_none() && input.enabled.is_none() {
        return Err(Error::new(
            Code::ModifierInvalidParameter,
            "",
            "provide at least one of params or enabled",
        ));
    }
    let scene = cx.scene();
    require_mesh_entity(scene, &input.entity, "/entity", false)?;
    let Some(stack) = scene.modifiers.get(&input.entity) else {
        return Err(Error::new(
            Code::ModifierNotFound,
            "/modifier",
            format!(
                "modifier {} not found on {}",
                quoted(&input.modifier),
                quoted(&input.entity)
            ),
        ));
    };
    let Some(pos) = stack.iter().position(|m| m.id == input.modifier) else {
        return Err(Error::new(
            Code::ModifierNotFound,
            "/modifier",
            format!(
                "modifier {} not found on {}",
                quoted(&input.modifier),
                quoted(&input.entity)
            ),
        ));
    };

    let current = &stack[pos];
    let new_kind = if let Some(patch) = &input.params {
        let Some(patch_obj) = patch.as_object() else {
            return Err(Error::new(
                Code::ModifierInvalidParameter,
                "/params",
                "params must be a JSON object",
            ));
        };
        let mut merged = kind_params_value(&current.kind);
        let merged_obj = merged.as_object_mut().expect("params object");
        for (k, v) in patch_obj {
            merged_obj.insert(k.clone(), v.clone());
        }
        let parsed = parse_kind(kind_type_arg(&current.kind), &merged)?;
        if let Some(target) = parsed.target_entity() {
            require_mesh_entity(scene, target, "/params/target", true)?;
        }
        parsed
    } else {
        current.kind.clone()
    };
    let new_enabled = input.enabled.unwrap_or(current.enabled);
    let old_mod = current.clone();
    let out_params = kind_params_value(&new_kind);

    let scene = cx.scene_mut();
    let slot = &mut scene.modifiers.get_mut(&input.entity).expect("checked")[pos];
    slot.kind = new_kind;
    slot.enabled = new_enabled;
    if let Err(err) = topological_entity_order(scene) {
        scene.modifiers.get_mut(&input.entity).expect("checked")[pos] = old_mod;
        return Err(err);
    }

    Ok(SetResult {
        entity: input.entity,
        modifier: input.modifier,
        enabled: new_enabled,
        params: out_params,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MoveInput {
    /// Mesh entity ID owning the modifier.
    entity: String,
    /// Modifier ID to move.
    modifier: String,
    /// Target 0-based index in the stack.
    index: usize,
}

#[derive(Serialize, JsonSchema)]
struct MoveResult {
    entity: String,
    modifier: String,
    index: usize,
}

fn op_move(cx: &mut EditContext, input: MoveInput) -> Result<MoveResult> {
    let scene = cx.scene_mut();
    require_mesh_entity(scene, &input.entity, "/entity", false)?;
    let Some(stack) = scene.modifiers.get_mut(&input.entity) else {
        return Err(Error::new(
            Code::ModifierNotFound,
            "/modifier",
            format!(
                "modifier {} not found on {}",
                quoted(&input.modifier),
                quoted(&input.entity)
            ),
        ));
    };
    let Some(pos) = stack.iter().position(|m| m.id == input.modifier) else {
        return Err(Error::new(
            Code::ModifierNotFound,
            "/modifier",
            format!(
                "modifier {} not found on {}",
                quoted(&input.modifier),
                quoted(&input.entity)
            ),
        ));
    };
    if input.index >= stack.len() {
        return Err(Error::new(
            Code::ModifierInvalidParameter,
            "/index",
            format!(
                "index {} out of range for stack length {}",
                input.index,
                stack.len()
            ),
        ));
    }
    let item = stack.remove(pos);
    stack.insert(input.index, item);
    Ok(MoveResult {
        entity: input.entity,
        modifier: input.modifier,
        index: input.index,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RemoveInput {
    /// Mesh entity ID owning the modifier.
    entity: String,
    /// Modifier ID to remove.
    modifier: String,
}

#[derive(Serialize, JsonSchema)]
struct RemoveResult {
    entity: String,
    modifier: String,
    remaining: usize,
}

fn op_remove(cx: &mut EditContext, input: RemoveInput) -> Result<RemoveResult> {
    let scene = cx.scene_mut();
    require_mesh_entity(scene, &input.entity, "/entity", false)?;
    let Some(stack) = scene.modifiers.get_mut(&input.entity) else {
        return Err(Error::new(
            Code::ModifierNotFound,
            "/modifier",
            format!(
                "modifier {} not found on {}",
                quoted(&input.modifier),
                quoted(&input.entity)
            ),
        ));
    };
    let Some(pos) = stack.iter().position(|m| m.id == input.modifier) else {
        return Err(Error::new(
            Code::ModifierNotFound,
            "/modifier",
            format!(
                "modifier {} not found on {}",
                quoted(&input.modifier),
                quoted(&input.entity)
            ),
        ));
    };
    stack.remove(pos);
    let remaining = stack.len();
    if remaining == 0 {
        scene.modifiers.remove(&input.entity);
    }
    Ok(RemoveResult {
        entity: input.entity,
        modifier: input.modifier,
        remaining,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ApplyInput {
    /// Mesh entity ID whose modifier stack is applied.
    entity: String,
    /// Optional modifier ID to apply through (inclusive). When omitted, applies the whole stack.
    through: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct ApplyResult {
    entity: String,
    mesh: String,
    applied: usize,
    remaining: usize,
    asset: String,
}

fn op_apply(cx: &mut EditContext, input: ApplyInput) -> Result<ApplyResult> {
    let scene = cx.scene();
    require_mesh_entity(scene, &input.entity, "/entity", false)?;
    let Some(stack) = scene.modifiers.get(&input.entity) else {
        return match input.through {
            Some(id) => Err(Error::new(
                Code::ModifierNotFound,
                "/through",
                format!(
                    "modifier {} not found on {}",
                    quoted(&id),
                    quoted(&input.entity)
                ),
            )),
            None => Err(Error::new(
                Code::ModifierNotFound,
                "/entity",
                format!("entity {} has no modifiers to apply", quoted(&input.entity)),
            )),
        };
    };
    let count = match &input.through {
        Some(id) => {
            let Some(pos) = stack.iter().position(|m| m.id == *id) else {
                return Err(Error::new(
                    Code::ModifierNotFound,
                    "/through",
                    format!(
                        "modifier {} not found on {}",
                        quoted(id),
                        quoted(&input.entity)
                    ),
                ));
            };
            pos + 1
        }
        None => stack.len(),
    };

    let order = dependency_order_for(scene, &input.entity)?;
    let world_mats =
        world_matrices_validated(scene).map_err(|e| Error::new(Code::SceneInvalid, "", e.0))?;
    let mut evaluated_map: BTreeMap<String, CachedEval> = BTreeMap::new();
    for id in order {
        if id == input.entity {
            break;
        }
        if scene
            .modifiers
            .get(&id)
            .is_some_and(|s| s.iter().any(|m| m.enabled))
        {
            evaluate_stack_for_entity(scene, &world_mats, &id, None, &mut evaluated_map)?;
        }
    }
    let (res, _) = evaluate_stack_for_entity(
        scene,
        &world_mats,
        &input.entity,
        Some(count),
        &mut evaluated_map,
    )?;

    let handle = MeshHandle::from_topology(res.mesh, None);
    let asset = handle.id().to_string();

    let scene = cx.scene_mut();
    let mesh_id = match &scene.entities[&input.entity].content {
        EntityKind::Mesh {
            geometry: Geometry::Asset { id },
            ..
        } if !is_mesh_shared(scene, &input.entity, id) => id.clone(),
        EntityKind::Mesh { .. } => {
            let new_id = allocate_unique_mesh_id(scene, &input.entity);
            if let Some(entity) = scene.entities.get_mut(&input.entity) {
                if let EntityKind::Mesh { geometry, .. } = &mut entity.content {
                    *geometry = Geometry::Asset { id: new_id.clone() };
                }
            }
            new_id
        }
        _ => unreachable!("checked"),
    };
    if let Ok((topo, _)) = handle.topology() {
        scene.prune_mesh_selections(&mesh_id, topo);
    }
    scene.mesh_assets.insert(mesh_id.clone(), handle);

    let stack = scene.modifiers.get_mut(&input.entity).expect("checked");
    stack.drain(0..count);
    let remaining = stack.len();
    if remaining == 0 {
        scene.modifiers.remove(&input.entity);
    }

    Ok(ApplyResult {
        entity: input.entity,
        mesh: mesh_id,
        applied: count,
        remaining,
        asset,
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum MeshSourceArg {
    #[default]
    Evaluated,
    Base,
}

#[derive(Serialize, JsonSchema)]
struct BoundsInfo {
    min: [f64; 3],
    max: [f64; 3],
    size: [f64; 3],
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EvaluateInput {
    /// Mesh entity ID to evaluate.
    entity: String,
    /// Evaluate full modifier stack (`evaluated`, default) or base mesh (`base`).
    #[serde(default)]
    source: MeshSourceArg,
}

#[derive(Serialize, JsonSchema)]
struct EvaluateResult {
    entity: String,
    source: MeshSourceArg,
    content_hash: String,
    cache_hit: bool,
    vertices: usize,
    edges: usize,
    faces: usize,
    corners: usize,
    triangles: usize,
    euler_characteristic: i64,
    non_manifold_edges: usize,
    bounds: Option<BoundsInfo>,
    volume: Option<f64>,
}

fn op_evaluate(cx: &mut QueryContext, input: EvaluateInput) -> Result<EvaluateResult> {
    let scene = cx.scene()?;
    let (geometry, _) = require_mesh_entity(scene, &input.entity, "/entity", false)?;

    let (mesh, content_hash, cache_hit) = match input.source {
        MeshSourceArg::Base => {
            let base = mesh_from_geometry(scene, geometry)?;
            let hash = mesh_content_hash(&base);
            (base, hash, false)
        }
        MeshSourceArg::Evaluated => {
            let order = dependency_order_for(scene, &input.entity)?;
            let world_mats = world_matrices_validated(scene)
                .map_err(|e| Error::new(Code::SceneInvalid, "", e.0))?;
            let mut evaluated_map: BTreeMap<String, CachedEval> = BTreeMap::new();
            for id in order {
                if id == input.entity {
                    break;
                }
                if scene
                    .modifiers
                    .get(&id)
                    .is_some_and(|s| s.iter().any(|m| m.enabled))
                {
                    evaluate_stack_for_entity(scene, &world_mats, &id, None, &mut evaluated_map)?;
                }
            }
            let (res, hit) = evaluate_stack_for_entity(
                scene,
                &world_mats,
                &input.entity,
                None,
                &mut evaluated_map,
            )?;
            (res.mesh, res.content_hash, hit)
        }
    };

    let vertices = mesh.count(Domain::Vertex);
    let edges = mesh.count(Domain::Edge);
    let faces = mesh.count(Domain::Face);
    let corners = mesh.count(Domain::Corner);
    let triangles = tri_mesh(&mesh).triangles.len();
    let euler_characteristic = vertices as i64 - edges as i64 + faces as i64;
    let non_manifold_edges = non_manifold_edge_count(&mesh);
    let bounds = mesh_bounds(&mesh).map(|(min, max, size)| BoundsInfo { min, max, size });
    let volume = closed_signed_volume(&mesh);

    Ok(EvaluateResult {
        entity: input.entity,
        source: input.source,
        content_hash,
        cache_hit,
        vertices,
        edges,
        faces,
        corners,
        triangles,
        euler_characteristic,
        non_manifold_edges,
        bounds,
        volume,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use formora_core::modifier::{ShrinkwrapMode, ShrinkwrapParams};
    use formora_core::scene::{Entity, Transform};

    fn unit_cube_scene() -> Scene {
        let mut s = Scene::default();
        let cube = mesh_from_geometry(
            &s,
            &Geometry::Cube {
                size: [2.0, 2.0, 2.0],
            },
        )
        .unwrap();
        s.mesh_assets
            .insert("a".into(), MeshHandle::from_topology(cube.clone(), None));
        s.mesh_assets
            .insert("b".into(), MeshHandle::from_topology(cube, None));
        s.entities.insert(
            "a".into(),
            Entity {
                name: "a".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Mesh {
                    geometry: Geometry::Asset { id: "a".into() },
                    material: None,
                },
            },
        );
        s.entities.insert(
            "b".into(),
            Entity {
                name: "b".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Mesh {
                    geometry: Geometry::Asset { id: "b".into() },
                    material: None,
                },
            },
        );
        s
    }

    #[test]
    fn review_shrinkwrap_cache_misses_when_both_entities_uniformly_scaled() {
        let mut s = unit_cube_scene();
        s.modifiers.insert(
            "a".into(),
            vec![Modifier {
                id: "m1".into(),
                enabled: true,
                kind: ModifierKind::Shrinkwrap(ShrinkwrapParams {
                    target: "b".into(),
                    mode: ShrinkwrapMode::NearestSurface,
                    offset: 0.5,
                }),
            }],
        );
        let wm1 = BTreeMap::from([("a".into(), DMat4::IDENTITY), ("b".into(), DMat4::IDENTITY)]);
        let mut map1 = BTreeMap::new();
        let (res1, _) = evaluate_stack_for_entity(&s, &wm1, "a", None, &mut map1).unwrap();

        let scale2 = DMat4::from_scale(DVec3::splat(2.0));
        let wm2 = BTreeMap::from([("a".into(), scale2), ("b".into(), scale2)]);
        let mut map2 = BTreeMap::new();
        let (res2, hit2) = evaluate_stack_for_entity(&s, &wm2, "a", None, &mut map2).unwrap();
        assert!(!hit2, "cache must miss when world scale changes");
        assert_ne!(res1.content_hash, res2.content_hash);
    }

    #[test]
    fn review_boolean_rejects_singular_transform() {
        let mut s = unit_cube_scene();
        s.modifiers.insert(
            "a".into(),
            vec![Modifier {
                id: "m1".into(),
                enabled: true,
                kind: ModifierKind::Boolean(BooleanParams {
                    target: "b".into(),
                    operation: BooleanModifierOp::Difference,
                }),
            }],
        );
        let singular = DMat4::from_scale(DVec3::new(0.0, 1.0, 1.0));
        let wm = BTreeMap::from([("a".into(), singular), ("b".into(), DMat4::IDENTITY)]);
        let mut map = BTreeMap::new();
        let err = match evaluate_stack_for_entity(&s, &wm, "a", None, &mut map) {
            Err(e) => e,
            Ok(_) => panic!("expected singular transform error"),
        };
        assert_eq!(err.code, Code::ModifierInvalidParameter);
    }
}
