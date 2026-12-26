//! Deterministic behavior tree engine and sight/hearing perception system (#178).
//! Uses `libm`, `BTreeMap`/`BTreeSet`, and zero `unsafe`.
use crate::navmesh::{NavMeshData, find_path};
use crate::runtime::EntityRuntimeState;
use crate::spatial::{SpatialRuntime, quat_from_yaw_pitch, yaw_from_quat};
use formora_core::error::{Code, Error, quoted};
use formora_core::game::{
    DEFAULT_MOVE_SPEED, FSM_COMPARE_OPS, GameValue, MAX_BT_DEPTH, MAX_BT_NODES,
    MAX_EVENT_PAYLOAD_BYTES, PerceptionComponent, normalize_f64,
};
use formora_core::operation::Result;
use formora_core::scene::{EntityKind, Scene};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

const KNOWN_NODE_TYPES: [&str; 8] = [
    "sequence",
    "selector",
    "inverter",
    "repeat",
    "wait",
    "move_to",
    "emit_event",
    "condition",
];

const RAD_TO_DEG: f64 = 180.0 / std::f64::consts::PI;

/// Result of ticking a single behavior tree node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BtStatus {
    Success,
    Failure,
    Running,
}

/// Validates a behavior tree JSON root node against depth, node count, and node-type limits.
pub fn validate_behavior_tree(root: &Value) -> Result<(usize, usize)> {
    let mut node_count = 0usize;
    let mut max_depth = 0usize;
    validate_node(root, 1, "/root", &mut node_count, &mut max_depth)?;
    Ok((node_count, max_depth))
}

fn validate_node(
    node: &Value,
    depth: usize,
    path: &str,
    node_count: &mut usize,
    max_depth: &mut usize,
) -> Result<()> {
    if depth > MAX_BT_DEPTH {
        return Err(Error::new(
            Code::AiTreeTooDeep,
            path,
            format!("behavior tree depth {depth} exceeds maximum depth of {MAX_BT_DEPTH}"),
        )
        .hint("flatten nested composite or decorator nodes"));
    }
    let Some(obj) = node.as_object() else {
        return Err(Error::new(
            Code::InputInvalid,
            path,
            "behavior tree node must be a JSON object",
        ));
    };
    *node_count += 1;
    if *node_count > MAX_BT_NODES {
        return Err(Error::new(
            Code::LimitExceeded,
            path,
            format!("behavior tree exceeds maximum of {MAX_BT_NODES} nodes"),
        ));
    }
    *max_depth = (*max_depth).max(depth);
    let Some(node_type) = obj.get("type").and_then(Value::as_str) else {
        return Err(Error::new(
            Code::AiUnknownNode,
            format!("{path}/type"),
            "behavior tree node is missing string field \"type\"",
        )
        .hint(
            "use sequence, selector, inverter, repeat, wait, move_to, emit_event, or condition",
        ));
    };
    if !KNOWN_NODE_TYPES.contains(&node_type) {
        return Err(Error::new(
            Code::AiUnknownNode,
            format!("{path}/type"),
            format!("unknown behavior tree node type {}", quoted(node_type)),
        )
        .hint(
            "use sequence, selector, inverter, repeat, wait, move_to, emit_event, or condition",
        ));
    }
    match node_type {
        "sequence" | "selector" => {
            let Some(children) = obj.get("children").and_then(Value::as_array) else {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("{path}/children"),
                    format!("{node_type} node requires a children array"),
                ));
            };
            for (idx, child) in children.iter().enumerate() {
                validate_node(
                    child,
                    depth + 1,
                    &format!("{path}/children/{idx}"),
                    node_count,
                    max_depth,
                )?;
            }
        }
        "inverter" | "repeat" => {
            let Some(child) = obj.get("child") else {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("{path}/child"),
                    format!("{node_type} node requires a child object"),
                ));
            };
            if node_type == "repeat" {
                if let Some(cnt) = obj.get("count") {
                    if cnt.as_u64().is_none_or(|c| c == 0) {
                        return Err(Error::new(
                            Code::InputInvalid,
                            format!("{path}/count"),
                            "repeat count must be a positive integer",
                        ));
                    }
                }
            }
            validate_node(
                child,
                depth + 1,
                &format!("{path}/child"),
                node_count,
                max_depth,
            )?;
        }
        "wait" => {
            if let Some(ticks) = obj.get("ticks") {
                if ticks.as_u64().is_none() {
                    return Err(Error::new(
                        Code::InputInvalid,
                        format!("{path}/ticks"),
                        "wait ticks must be a non-negative integer",
                    ));
                }
            }
        }
        "emit_event" => {
            let ev_name = obj
                .get("event")
                .or_else(|| obj.get("name"))
                .and_then(Value::as_str);
            if ev_name.is_none_or(|s| s.trim().is_empty()) {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("{path}/event"),
                    "emit_event requires a non-empty string field \"event\"",
                ));
            }
            if let Some(payload) = obj.get("payload") {
                let len = serde_json::to_vec(payload).map_or(usize::MAX, |b| b.len());
                if len > MAX_EVENT_PAYLOAD_BYTES {
                    return Err(Error::new(
                        Code::LimitExceeded,
                        format!("{path}/payload"),
                        format!("emit_event payload exceeds {MAX_EVENT_PAYLOAD_BYTES} bytes"),
                    ));
                }
            }
        }
        "condition" => {
            let Some(check) = obj.get("check").and_then(Value::as_str) else {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("{path}/check"),
                    "condition node requires string field \"check\"",
                ));
            };
            if !matches!(
                check,
                "has_perceived_target"
                    | "sees_target"
                    | "distance_within"
                    | "variable_equals"
                    | "variable_compare"
                    | "blackboard_exists"
            ) {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("{path}/check"),
                    format!("unknown condition check {}", quoted(check)),
                ));
            }
            if check == "variable_compare" {
                let op = obj.get("op").and_then(Value::as_str).unwrap_or("");
                if !FSM_COMPARE_OPS.contains(&op) {
                    return Err(Error::new(
                        Code::InputInvalid,
                        format!("{path}/op"),
                        format!("invalid comparison operator {}", quoted(op)),
                    ));
                }
            }
        }
        "move_to" => {
            if let Some(target) = obj.get("target") {
                if let Some(arr) = target.as_array() {
                    if arr.len() != 3 || !arr.iter().all(|v| v.as_f64().is_some_and(f64::is_finite))
                    {
                        return Err(Error::new(
                            Code::InputInvalid,
                            format!("{path}/target"),
                            "move_to target array must be [x, y, z] finite numbers",
                        ));
                    }
                } else if !target.is_string() {
                    return Err(Error::new(
                        Code::InputInvalid,
                        format!("{path}/target"),
                        "move_to target must be [x, y, z] or an entity ID string",
                    ));
                }
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}

/// One target currently visible or remembered in an entity's perception memory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PerceivedEntry {
    pub entity: String,
    pub via: String,
    pub visible: bool,
    pub distance: f64,
    pub position: [f64; 3],
    pub last_seen_tick: u64,
    pub memory_remaining_ticks: u64,
}

/// State returned by `play.ai_state`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AiStateResult {
    pub entity: String,
    pub at_tick: u64,
    pub seed: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_node_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_status: Option<BtStatus>,
    pub blackboard: BTreeMap<String, Value>,
    pub perceived: Vec<PerceivedEntry>,
}

#[derive(Debug, Clone)]
struct TreeInstance {
    id: String,
    root: Value,
    /// Per-node wait counters keyed by node path.
    wait_elapsed: BTreeMap<String, u64>,
    /// Per-node repeat counters keyed by node path.
    repeat_count: BTreeMap<String, u64>,
    /// Cached navmesh path for `move_to`.
    cached_paths: BTreeMap<String, ([f64; 3], Vec<[f64; 3]>)>,
    /// Active running/last-visited node path.
    active_node_path: String,
    last_status: BtStatus,
    blackboard: BTreeMap<String, Value>,
}

impl TreeInstance {
    fn new(id: String, root: Value) -> Self {
        Self {
            id,
            root,
            wait_elapsed: BTreeMap::new(),
            repeat_count: BTreeMap::new(),
            cached_paths: BTreeMap::new(),
            active_node_path: "0".to_owned(),
            last_status: BtStatus::Running,
            blackboard: BTreeMap::new(),
        }
    }
}

/// Inputs shared across all entities during one AI simulation tick.
pub struct AiTickInput<'a> {
    pub tick: u64,
    pub tick_rate: u32,
    pub scene: &'a Scene,
    pub spatial: &'a SpatialRuntime,
    pub variables: &'a BTreeMap<String, GameValue>,
    pub noise_events: &'a [(Option<String>, Value)],
}

/// Deterministic AI subsystem managing perception and behavior trees.
pub struct AiSystem {
    perceptions: BTreeMap<String, PerceptionComponent>,
    perceived: BTreeMap<String, BTreeMap<String, PerceivedEntry>>,
    trees: BTreeMap<String, TreeInstance>,
    navmesh: Option<NavMeshData>,
    door_entities: BTreeSet<String>,
    active: bool,
}

impl AiSystem {
    pub fn from_scene(scene: &Scene, navmesh: Option<NavMeshData>) -> Self {
        let mut perceptions = BTreeMap::new();
        let mut trees = BTreeMap::new();
        for (entity_id, comps) in &scene.game.components {
            if let Some(p) = &comps.perception {
                perceptions.insert(entity_id.clone(), p.clone());
            }
            if let Some(bt_id) = &comps.behavior_tree {
                if let Some(doc) = scene.game.behavior_trees.get(bt_id) {
                    trees.insert(
                        entity_id.clone(),
                        TreeInstance::new(bt_id.clone(), doc.root.clone()),
                    );
                }
            }
        }
        let door_entities = scene.doors.values().map(|d| d.entity.clone()).collect();
        let active = !perceptions.is_empty() || !trees.is_empty();
        Self {
            perceptions,
            perceived: BTreeMap::new(),
            trees,
            navmesh,
            door_entities,
            active,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Evaluates sight perception once (used so `play.ai_state --at-tick 0` sees tick-0 targets).
    pub fn evaluate_initial_perception(
        &mut self,
        scene: &Scene,
        spatial: &SpatialRuntime,
        entities: &BTreeMap<String, EntityRuntimeState>,
    ) {
        if self.perceptions.is_empty() {
            return;
        }
        self.step_perception(0, scene, spatial, entities, &[]);
    }

    /// Runs one tick of perception + behavior trees, returning `(event_name, entity, payload)`
    /// tuples emitted by `emit_event` nodes.
    pub fn step_tick(
        &mut self,
        ctx: AiTickInput<'_>,
        entities: &mut BTreeMap<String, EntityRuntimeState>,
    ) -> Vec<(String, Option<String>, Value)> {
        if !self.active {
            return Vec::new();
        }
        let AiTickInput {
            tick,
            tick_rate,
            scene,
            spatial,
            variables,
            noise_events,
        } = ctx;
        if !self.perceptions.is_empty() {
            self.step_perception(tick, scene, spatial, entities, noise_events);
        }
        let mut emitted = Vec::new();
        let dt = 1.0 / f64::from(tick_rate);
        let entity_ids: Vec<String> = self.trees.keys().cloned().collect();
        let player_moving = spatial
            .axis_values
            .get("move_forward")
            .is_some_and(|v| v.abs() > 1e-6)
            || spatial
                .axis_values
                .get("move_right")
                .is_some_and(|v| v.abs() > 1e-6);

        for entity_id in entity_ids {
            let root = self.trees[&entity_id].root.clone();
            let perceived_list: Vec<PerceivedEntry> = self
                .perceived
                .get(&entity_id)
                .map(|m| m.values().cloned().collect())
                .unwrap_or_default();
            if let Some(first) = perceived_list.first() {
                if let Some(tree) = self.trees.get_mut(&entity_id) {
                    tree.blackboard.insert("target".into(), json!(first.entity));
                    tree.blackboard
                        .insert("target_position".into(), json!(first.position));
                }
            }
            let status = self.eval_node(
                &entity_id,
                &root,
                "0",
                1,
                dt,
                tick,
                spatial,
                entities,
                variables,
                &perceived_list,
                player_moving,
                &mut emitted,
            );
            if let Some(tree) = self.trees.get_mut(&entity_id) {
                tree.last_status = status;
            }
        }
        emitted
    }

    fn step_perception(
        &mut self,
        tick: u64,
        scene: &Scene,
        spatial: &SpatialRuntime,
        entities: &BTreeMap<String, EntityRuntimeState>,
        noise_events: &[(Option<String>, Value)],
    ) {
        let obs_ids: Vec<String> = self.perceptions.keys().cloned().collect();
        for obs_id in obs_ids {
            let spec = self.perceptions[&obs_id].clone();
            let Some(obs_state) = entities.get(&obs_id) else {
                continue;
            };
            let forward_yaw = yaw_from_quat(obs_state.rotation);
            let (fy, fx) = libm::sincos(forward_yaw);
            let half_angle_deg = spec.sight_angle_degrees * 0.5;
            let mem_map = self.perceived.entry(obs_id.clone()).or_default();

            // Decay existing memory entries by 1 tick and mark not currently visible.
            let mut expired = Vec::new();
            for (tid, entry) in mem_map.iter_mut() {
                entry.visible = false;
                if entry.memory_remaining_ticks > 0 {
                    entry.memory_remaining_ticks -= 1;
                }
                if entry.memory_remaining_ticks == 0 {
                    expired.push(tid.clone());
                }
            }
            for tid in expired {
                mem_map.remove(&tid);
            }

            // Sight checks against dynamic/actor entities (excluding static floor/walls, doors, triggers, cameras, lights).
            let door_refs: BTreeSet<&str> = self.door_entities.iter().map(String::as_str).collect();
            for (tid, tstate) in entities {
                if tid == &obs_id || self.door_entities.contains(tid) {
                    continue;
                }
                let Some(scene_ent) = scene.entities.get(tid) else {
                    continue;
                };
                if matches!(
                    scene_ent.content,
                    EntityKind::Camera { .. } | EntityKind::Light { .. }
                ) || spatial.triggers.contains_key(tid)
                    || !crate::navmesh::is_dynamic_entity(scene, tid, &door_refs)
                {
                    continue;
                }
                let obs_eye_z = if obs_state.position[2] < 0.1 {
                    obs_state.position[2] + 0.8
                } else {
                    obs_state.position[2]
                };
                let t_eye_z = if tstate.position[2] < 0.1 {
                    tstate.position[2] + 0.8
                } else {
                    tstate.position[2]
                };
                let dx = tstate.position[0] - obs_state.position[0];
                let dy = tstate.position[1] - obs_state.position[1];
                let dz = t_eye_z - obs_eye_z;
                let dist = libm::sqrt(dx * dx + dy * dy + dz * dz);
                if dist > spec.sight_range + 1e-9 {
                    continue;
                }
                let horiz = libm::sqrt(dx * dx + dy * dy);
                if horiz > 1e-9 && spec.sight_angle_degrees < 360.0 {
                    let dot = ((dx / horiz) * fx + (dy / horiz) * fy).clamp(-1.0, 1.0);
                    let angle_deg = libm::acos(dot) * RAD_TO_DEG;
                    if angle_deg > half_angle_deg + 1e-9 {
                        continue;
                    }
                }
                let start = [
                    obs_state.position[0] as f32,
                    obs_state.position[1] as f32,
                    obs_eye_z as f32,
                ];
                let end = [
                    tstate.position[0] as f32,
                    tstate.position[1] as f32,
                    t_eye_z as f32,
                ];
                let blocked = spatial
                    .build_occluders(scene, entities, &obs_id, tid)
                    .is_ok_and(|occ| occ.blocks(start, end));
                if !blocked {
                    mem_map.insert(
                        tid.clone(),
                        PerceivedEntry {
                            entity: tid.clone(),
                            via: "sight".into(),
                            visible: true,
                            distance: normalize_f64(dist),
                            position: tstate.position.map(normalize_f64),
                            last_seen_tick: tick,
                            memory_remaining_ticks: spec.memory_ticks,
                        },
                    );
                }
            }

            // Hearing checks against `noise` events emitted on this tick.
            for (src_entity, payload) in noise_events {
                if src_entity.as_deref() == Some(obs_id.as_str()) {
                    continue;
                }
                let src_pos = payload
                    .get("position")
                    .and_then(Value::as_array)
                    .filter(|a| a.len() == 3)
                    .and_then(|a| Some([a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?]))
                    .or_else(|| {
                        src_entity
                            .as_ref()
                            .and_then(|id| entities.get(id))
                            .map(|e| e.position)
                    });
                let Some(pos) = src_pos else { continue };
                let dx = pos[0] - obs_state.position[0];
                let dy = pos[1] - obs_state.position[1];
                let dz = pos[2] - obs_state.position[2];
                let dist = libm::sqrt(dx * dx + dy * dy + dz * dz);
                if dist <= spec.hearing_range + 1e-9 {
                    let key = src_entity.clone().unwrap_or_else(|| "noise".to_owned());
                    let existing_visible = mem_map.get(&key).is_some_and(|e| e.visible);
                    mem_map.insert(
                        key.clone(),
                        PerceivedEntry {
                            entity: key,
                            via: if existing_visible {
                                "sight".into()
                            } else {
                                "hearing".into()
                            },
                            visible: existing_visible,
                            distance: normalize_f64(dist),
                            position: pos.map(normalize_f64),
                            last_seen_tick: tick,
                            memory_remaining_ticks: spec.memory_ticks,
                        },
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_node(
        &mut self,
        entity_id: &str,
        node: &Value,
        path: &str,
        depth: usize,
        dt: f64,
        tick: u64,
        spatial: &SpatialRuntime,
        entities: &mut BTreeMap<String, EntityRuntimeState>,
        variables: &BTreeMap<String, GameValue>,
        perceived: &[PerceivedEntry],
        player_moving: bool,
        emitted: &mut Vec<(String, Option<String>, Value)>,
    ) -> BtStatus {
        if depth > MAX_BT_DEPTH {
            return BtStatus::Failure;
        }
        let Some(obj) = node.as_object() else {
            return BtStatus::Failure;
        };
        let node_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if let Some(tree) = self.trees.get_mut(entity_id) {
            tree.active_node_path = path.to_owned();
        }
        match node_type {
            "sequence" => {
                let Some(children) = obj.get("children").and_then(Value::as_array) else {
                    return BtStatus::Failure;
                };
                for (i, child) in children.iter().enumerate() {
                    let child_path = format!("{path}/{i}");
                    let status = self.eval_node(
                        entity_id,
                        child,
                        &child_path,
                        depth + 1,
                        dt,
                        tick,
                        spatial,
                        entities,
                        variables,
                        perceived,
                        player_moving,
                        emitted,
                    );
                    if status != BtStatus::Success {
                        return status;
                    }
                }
                BtStatus::Success
            }
            "selector" => {
                let Some(children) = obj.get("children").and_then(Value::as_array) else {
                    return BtStatus::Failure;
                };
                for (i, child) in children.iter().enumerate() {
                    let child_path = format!("{path}/{i}");
                    let status = self.eval_node(
                        entity_id,
                        child,
                        &child_path,
                        depth + 1,
                        dt,
                        tick,
                        spatial,
                        entities,
                        variables,
                        perceived,
                        player_moving,
                        emitted,
                    );
                    if status != BtStatus::Failure {
                        return status;
                    }
                }
                BtStatus::Failure
            }
            "inverter" => {
                let Some(child) = obj.get("child") else {
                    return BtStatus::Failure;
                };
                match self.eval_node(
                    entity_id,
                    child,
                    &format!("{path}/0"),
                    depth + 1,
                    dt,
                    tick,
                    spatial,
                    entities,
                    variables,
                    perceived,
                    player_moving,
                    emitted,
                ) {
                    BtStatus::Success => BtStatus::Failure,
                    BtStatus::Failure => BtStatus::Success,
                    BtStatus::Running => BtStatus::Running,
                }
            }
            "repeat" => {
                let Some(child) = obj.get("child") else {
                    return BtStatus::Failure;
                };
                let limit = obj.get("count").and_then(Value::as_u64);
                let status = self.eval_node(
                    entity_id,
                    child,
                    &format!("{path}/0"),
                    depth + 1,
                    dt,
                    tick,
                    spatial,
                    entities,
                    variables,
                    perceived,
                    player_moving,
                    emitted,
                );
                if status == BtStatus::Running {
                    return BtStatus::Running;
                }
                let Some(tree) = self.trees.get_mut(entity_id) else {
                    return BtStatus::Failure;
                };
                let count = tree.repeat_count.entry(path.to_owned()).or_insert(0);
                *count += 1;
                if let Some(max) = limit {
                    if *count >= max {
                        tree.repeat_count.remove(path);
                        return BtStatus::Success;
                    }
                }
                BtStatus::Running
            }
            "wait" => {
                let needed = obj.get("ticks").and_then(Value::as_u64).unwrap_or(1);
                let Some(tree) = self.trees.get_mut(entity_id) else {
                    return BtStatus::Failure;
                };
                let elapsed = tree.wait_elapsed.entry(path.to_owned()).or_insert(0);
                if *elapsed >= needed {
                    return BtStatus::Success;
                }
                *elapsed += 1;
                if *elapsed >= needed {
                    BtStatus::Success
                } else {
                    BtStatus::Running
                }
            }
            "emit_event" => {
                let key = format!("__emitted:{path}");
                let already = self
                    .trees
                    .get(entity_id)
                    .is_some_and(|t| t.blackboard.contains_key(&key));
                if !already {
                    let ev_name = obj
                        .get("event")
                        .or_else(|| obj.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let ev_entity = obj
                        .get("entity")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or_else(|| Some(entity_id.to_owned()));
                    let payload = obj.get("payload").cloned().unwrap_or(Value::Null);
                    emitted.push((ev_name, ev_entity, payload));
                    if let Some(tree) = self.trees.get_mut(entity_id) {
                        tree.blackboard.insert(key, json!(true));
                    }
                }
                BtStatus::Success
            }
            "condition" => {
                let check = obj.get("check").and_then(Value::as_str).unwrap_or("");
                let ok = match check {
                    "has_perceived_target" | "sees_target" => {
                        let target_filter = obj.get("target").and_then(Value::as_str);
                        perceived.iter().any(|p| {
                            (target_filter.is_none() || target_filter == Some(p.entity.as_str()))
                                && (check != "sees_target" || p.visible)
                        })
                    }
                    "distance_within" => {
                        let max_d = obj.get("distance").and_then(Value::as_f64).unwrap_or(0.0);
                        let target_id = obj.get("target").and_then(Value::as_str);
                        let tpos = if target_id == Some("perceived_target") || target_id.is_none() {
                            perceived.first().map(|p| p.position)
                        } else {
                            target_id
                                .and_then(|id| entities.get(id))
                                .map(|e| e.position)
                        };
                        match (entities.get(entity_id), tpos) {
                            (Some(me), Some(tp)) => {
                                let dx = tp[0] - me.position[0];
                                let dy = tp[1] - me.position[1];
                                libm::sqrt(dx * dx + dy * dy) <= max_d + 1e-9
                            }
                            _ => false,
                        }
                    }
                    "variable_equals" | "variable_compare" => {
                        let var_name = obj.get("variable").and_then(Value::as_str).unwrap_or("");
                        let op = if check == "variable_equals" {
                            "=="
                        } else {
                            obj.get("op").and_then(Value::as_str).unwrap_or("==")
                        };
                        let expected = obj.get("value").and_then(|v| GameValue::from_json(v).ok());
                        let actual = variables.get(var_name);
                        match (actual, expected) {
                            (Some(a), Some(b)) => {
                                let cond = formora_core::game::VariableCondition {
                                    name: var_name.to_owned(),
                                    op: op.to_owned(),
                                    value: b,
                                };
                                cond.evaluate(Some(a))
                            }
                            _ => false,
                        }
                    }
                    "blackboard_exists" => {
                        let key = obj.get("key").and_then(Value::as_str).unwrap_or("");
                        self.trees
                            .get(entity_id)
                            .is_some_and(|t| t.blackboard.contains_key(key))
                    }
                    _ => false,
                };
                if ok {
                    BtStatus::Success
                } else {
                    BtStatus::Failure
                }
            }
            "move_to" => {
                let respect_player = obj
                    .get("respect_player_input")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if respect_player && player_moving {
                    return BtStatus::Running;
                }
                let target_pos = self.resolve_move_target(entity_id, obj, entities, perceived);
                let Some(goal) = target_pos else {
                    return BtStatus::Failure;
                };
                let stop_distance = obj
                    .get("stop_distance")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.5);
                let speed = obj
                    .get("speed")
                    .and_then(Value::as_f64)
                    .or_else(|| spatial.characters.get(entity_id).map(|c| c.speed))
                    .unwrap_or(DEFAULT_MOVE_SPEED);
                let Some(me) = entities.get(entity_id).cloned() else {
                    return BtStatus::Failure;
                };
                let dx_goal = goal[0] - me.position[0];
                let dy_goal = goal[1] - me.position[1];
                let dist_goal = libm::sqrt(dx_goal * dx_goal + dy_goal * dy_goal);
                if dist_goal <= stop_distance + 1e-9 {
                    if let Some(st) = entities.get_mut(entity_id) {
                        st.set_linear_velocity([0.0, 0.0, 0.0], tick + 1);
                    }
                    return BtStatus::Success;
                }

                let steer_target = self.next_waypoint(entity_id, path, me.position, goal);
                let mut vx = steer_target[0] - me.position[0];
                let mut vy = steer_target[1] - me.position[1];
                let vlen = libm::sqrt(vx * vx + vy * vy);
                if vlen > 1e-9 {
                    vx = (vx / vlen) * speed;
                    vy = (vy / vlen) * speed;
                }

                // Simple disc separation against other characters so actors don't stack.
                if let Some(my_ch) = spatial.characters.get(entity_id) {
                    let mut sep_x = 0.0;
                    let mut sep_y = 0.0;
                    for (oid, och) in &spatial.characters {
                        if oid == entity_id {
                            continue;
                        }
                        if let Some(ost) = entities.get(oid) {
                            let ddx = me.position[0] - ost.position[0];
                            let ddy = me.position[1] - ost.position[1];
                            let d = libm::sqrt(ddx * ddx + ddy * ddy);
                            let min_d = my_ch.radius + och.radius;
                            if d > 1e-6 && d < min_d {
                                let push = (min_d - d) / min_d;
                                sep_x += (ddx / d) * push * speed * 0.5;
                                sep_y += (ddy / d) * push * speed * 0.5;
                            }
                        }
                    }
                    vx += sep_x;
                    vy += sep_y;
                }

                let disp = [vx * dt, vy * dt, 0.0];
                let next_pos = if spatial.has_character(entity_id) {
                    spatial.move_character(entity_id, entities, me.position, disp)
                } else {
                    [
                        normalize_f64(me.position[0] + disp[0]),
                        normalize_f64(me.position[1] + disp[1]),
                        normalize_f64(me.position[2]),
                    ]
                };
                let move_dx = next_pos[0] - me.position[0];
                let move_dy = next_pos[1] - me.position[1];
                let yaw_deg = if move_dx.abs() > 1e-9 || move_dy.abs() > 1e-9 {
                    Some(libm::atan2(move_dy, move_dx) * RAD_TO_DEG)
                } else {
                    None
                };
                if let Some(st) = entities.get_mut(entity_id) {
                    st.position = next_pos;
                    if let Some(yd) = yaw_deg {
                        st.rotation = quat_from_yaw_pitch(yd, 0.0);
                    }
                    st.set_linear_velocity([0.0, 0.0, 0.0], tick + 1);
                }
                let ndx = goal[0] - next_pos[0];
                let ndy = goal[1] - next_pos[1];
                if libm::sqrt(ndx * ndx + ndy * ndy) <= stop_distance + 1e-9 {
                    BtStatus::Success
                } else {
                    BtStatus::Running
                }
            }
            _ => BtStatus::Failure,
        }
    }

    fn resolve_move_target(
        &self,
        _entity_id: &str,
        obj: &Map<String, Value>,
        entities: &BTreeMap<String, EntityRuntimeState>,
        perceived: &[PerceivedEntry],
    ) -> Option<[f64; 3]> {
        if obj
            .get("target_from_perception")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return perceived.first().map(|p| p.position);
        }
        if let Some(ent_id) = obj.get("entity").and_then(Value::as_str) {
            return entities.get(ent_id).map(|e| e.position);
        }
        if let Some(target) = obj.get("target") {
            if let Some(arr) = target.as_array() {
                if arr.len() == 3 {
                    return Some([arr[0].as_f64()?, arr[1].as_f64()?, arr[2].as_f64()?]);
                }
            }
            if let Some(s) = target.as_str() {
                if s == "perceived_target" {
                    return perceived.first().map(|p| p.position);
                }
                return entities.get(s).map(|e| e.position);
            }
        }
        None
    }

    fn next_waypoint(
        &mut self,
        entity_id: &str,
        node_path: &str,
        pos: [f64; 3],
        goal: [f64; 3],
    ) -> [f64; 3] {
        let Some(mesh) = &self.navmesh else {
            return goal;
        };
        let needs_recompute = self
            .trees
            .get(entity_id)
            .and_then(|t| t.cached_paths.get(node_path))
            .is_none_or(|(cached_goal, wps)| {
                let gd = libm::sqrt(
                    (cached_goal[0] - goal[0]).powi(2) + (cached_goal[1] - goal[1]).powi(2),
                );
                gd > 0.25 || wps.is_empty()
            });
        if needs_recompute {
            if let Ok(res) = find_path(mesh, pos, goal) {
                let mut wps = res.waypoints;
                if wps.len() > 1 {
                    wps.remove(0);
                }
                if let Some(tree) = self.trees.get_mut(entity_id) {
                    tree.cached_paths.insert(node_path.to_owned(), (goal, wps));
                }
            } else {
                return goal;
            }
        }
        let Some(tree) = self.trees.get_mut(entity_id) else {
            return goal;
        };
        let Some((_, wps)) = tree.cached_paths.get_mut(node_path) else {
            return goal;
        };
        while wps.len() > 1 {
            let d = libm::sqrt((wps[0][0] - pos[0]).powi(2) + (wps[0][1] - pos[1]).powi(2));
            if d <= 0.15 {
                wps.remove(0);
            } else {
                break;
            }
        }
        wps.first().copied().unwrap_or(goal)
    }

    /// Returns deterministic snapshot JSON merged into `result.systems.ai`.
    pub fn snapshot(&self) -> Option<Value> {
        if !self.active {
            return None;
        }
        let mut entities_map = Map::new();
        let mut all_ids: BTreeSet<&str> = BTreeSet::new();
        for id in self.perceptions.keys() {
            all_ids.insert(id.as_str());
        }
        for id in self.trees.keys() {
            all_ids.insert(id.as_str());
        }
        for id in all_ids {
            let mut obj = Map::new();
            if let Some(tree) = self.trees.get(id) {
                obj.insert("tree_id".into(), json!(tree.id));
                obj.insert("active_node_path".into(), json!(tree.active_node_path));
                obj.insert("last_status".into(), json!(tree.last_status));
                let bb: Map<String, Value> = tree
                    .blackboard
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                obj.insert("blackboard".into(), Value::Object(bb));
            }
            let perceived: Vec<&PerceivedEntry> = self
                .perceived
                .get(id)
                .map(|m| m.values().collect())
                .unwrap_or_default();
            obj.insert("perceived".into(), json!(perceived));
            entities_map.insert(id.to_owned(), Value::Object(obj));
        }
        Some(Value::Object(entities_map))
    }

    /// Builds the `play.ai_state` query response for `entity`.
    pub fn query_state(&self, entity: &str, at_tick: u64, seed: u64) -> AiStateResult {
        let tree = self.trees.get(entity);
        let perceived = self
            .perceived
            .get(entity)
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        AiStateResult {
            entity: entity.to_owned(),
            at_tick,
            seed,
            active_node_path: tree.map(|t| t.active_node_path.clone()),
            last_status: tree.map(|t| t.last_status),
            blackboard: tree.map(|t| t.blackboard.clone()).unwrap_or_default(),
            perceived,
        }
    }

    /// Captures full deterministic AI state (behavior trees, cached paths, perception memory).
    pub fn save_state(&self) -> Option<AiSystemSaveState> {
        if !self.active {
            return None;
        }
        let trees = self
            .trees
            .iter()
            .map(|(entity_id, tree)| {
                (
                    entity_id.clone(),
                    TreeSaveState {
                        id: tree.id.clone(),
                        wait_elapsed: tree.wait_elapsed.clone(),
                        repeat_count: tree.repeat_count.clone(),
                        cached_paths: tree.cached_paths.clone(),
                        active_node_path: tree.active_node_path.clone(),
                        last_status: tree.last_status,
                        blackboard: tree.blackboard.clone(),
                    },
                )
            })
            .collect();
        Some(AiSystemSaveState {
            perceived: self.perceived.clone(),
            trees,
        })
    }

    /// Restores full deterministic AI state from a `.fsave` snapshot.
    pub fn restore_state(&mut self, state: &AiSystemSaveState) {
        self.perceived = state.perceived.clone();
        for (entity_id, saved) in &state.trees {
            if let Some(tree) = self.trees.get_mut(entity_id) {
                tree.wait_elapsed = saved.wait_elapsed.clone();
                tree.repeat_count = saved.repeat_count.clone();
                tree.cached_paths = saved.cached_paths.clone();
                tree.active_node_path = saved.active_node_path.clone();
                tree.last_status = saved.last_status;
                tree.blackboard = saved.blackboard.clone();
            }
        }
    }
}

/// Serializable state of one behavior tree instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeSaveState {
    pub id: String,
    #[serde(default)]
    pub wait_elapsed: BTreeMap<String, u64>,
    #[serde(default)]
    pub repeat_count: BTreeMap<String, u64>,
    #[serde(default)]
    pub cached_paths: BTreeMap<String, ([f64; 3], Vec<[f64; 3]>)>,
    pub active_node_path: String,
    pub last_status: BtStatus,
    #[serde(default)]
    pub blackboard: BTreeMap<String, Value>,
}

/// Serializable state of [`AiSystem`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AiSystemSaveState {
    #[serde(default)]
    pub perceived: BTreeMap<String, BTreeMap<String, PerceivedEntry>>,
    #[serde(default)]
    pub trees: BTreeMap<String, TreeSaveState>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Runtime;
    use formora_core::game::{BehaviorTreeDoc, CharacterComponent, EntityGameComponents};
    use formora_core::scene::{Entity, Geometry, Transform};

    fn cube(size: [f64; 3], pos: [f64; 3]) -> Entity {
        Entity {
            name: "cube".into(),
            parent: None,
            transform: Transform {
                translation: pos,
                ..Transform::default()
            },
            content: EntityKind::Mesh {
                geometry: Geometry::Cube { size },
                material: None,
            },
        }
    }

    #[test]
    fn hearing_detects_noise_within_range_and_decays_memory() {
        let mut scene = Scene::default();
        scene
            .entities
            .insert("guard".into(), cube([0.5, 0.5, 1.8], [0.0, 0.0, 0.9]));
        scene
            .entities
            .insert("robot".into(), cube([0.5, 0.5, 1.6], [4.0, 0.0, 0.8]));
        scene.game.components.insert(
            "guard".into(),
            EntityGameComponents {
                perception: Some(PerceptionComponent {
                    sight_range: 0.0,
                    sight_angle_degrees: 0.0,
                    hearing_range: 6.0,
                    memory_ticks: 3,
                }),
                ..EntityGameComponents::default()
            },
        );
        scene.game.components.insert(
            "robot".into(),
            EntityGameComponents {
                character: Some(CharacterComponent {
                    radius: 0.3,
                    height: 1.6,
                    speed: 2.0,
                }),
                ..EntityGameComponents::default()
            },
        );
        let rt = Runtime::from_scene(&scene, 60, 1, 10).unwrap();
        let mut ai = AiSystem::from_scene(&scene, None);
        let mut entities = rt.entities().clone();
        let vars = BTreeMap::new();

        let tick_input = |tick, noise_events| AiTickInput {
            tick,
            tick_rate: 60,
            scene: &scene,
            spatial: rt.spatial(),
            variables: &vars,
            noise_events,
        };

        // Noise outside hearing range (10 m > 6 m) is ignored.
        let far_noise = vec![(Some("robot".into()), json!({"position": [10.0, 0.0, 0.0]}))];
        ai.step_tick(tick_input(0, &far_noise), &mut entities);
        assert!(ai.query_state("guard", 1, 1).perceived.is_empty());

        // Noise inside hearing range (4 m <= 6 m) is detected with memory_ticks = 3.
        let near_noise = vec![(Some("robot".into()), json!({"position": [4.0, 0.0, 0.0]}))];
        ai.step_tick(tick_input(1, &near_noise), &mut entities);
        let st1 = ai.query_state("guard", 2, 1);
        assert_eq!(st1.perceived.len(), 1);
        assert_eq!(st1.perceived[0].via, "hearing");
        assert_eq!(st1.perceived[0].memory_remaining_ticks, 3);

        // Decays over 3 silent ticks and expires.
        for t in 2..=4 {
            ai.step_tick(tick_input(t, &[]), &mut entities);
            if t < 4 {
                assert_eq!(
                    ai.query_state("guard", t + 1, 1).perceived[0].memory_remaining_ticks,
                    4 - t
                );
            }
        }
        assert!(ai.query_state("guard", 5, 1).perceived.is_empty());
    }

    #[test]
    fn disc_separation_pushes_overlapping_characters_apart() {
        let mut scene = Scene::default();
        scene
            .entities
            .insert("a".into(), cube([0.5, 0.5, 1.6], [0.0, 0.0, 0.0]));
        scene
            .entities
            .insert("b".into(), cube([0.5, 0.5, 1.6], [0.0, 0.2, 0.0]));
        scene.game.behavior_trees.insert(
            "move_a".into(),
            BehaviorTreeDoc {
                entity: Some("a".into()),
                root: json!({"type": "move_to", "target": [5.0, 0.0, 0.0], "stop_distance": 0.1}),
            },
        );
        for (id, bt) in [("a", Some("move_a".into())), ("b", None)] {
            scene.game.components.insert(
                id.into(),
                EntityGameComponents {
                    character: Some(CharacterComponent {
                        radius: 0.4,
                        height: 1.6,
                        speed: 2.0,
                    }),
                    behavior_tree: bt,
                    ..EntityGameComponents::default()
                },
            );
        }
        let rt = Runtime::from_scene(&scene, 60, 1, 10).unwrap();
        let mut ai = AiSystem::from_scene(&scene, None);
        let mut entities = rt.entities().clone();
        let vars = BTreeMap::new();
        ai.step_tick(
            AiTickInput {
                tick: 0,
                tick_rate: 60,
                scene: &scene,
                spatial: rt.spatial(),
                variables: &vars,
                noise_events: &[],
            },
            &mut entities,
        );
        // `b` is at y=+0.2, overlapping `a` at y=0.0 (min_d = 0.8), so separation pushes `a` toward -Y.
        assert!(
            entities["a"].position[1] < 0.0,
            "expected negative Y separation push, got {}",
            entities["a"].position[1]
        );
    }

    #[test]
    fn bt_selector_inverter_repeat_and_conditions() {
        let root = json!({
            "type": "selector",
            "children": [
                {
                    "type": "inverter",
                    "child": {"type": "condition", "check": "variable_equals", "variable": "flag", "value": true}
                },
                {
                    "type": "repeat",
                    "count": 2,
                    "child": {"type": "condition", "check": "variable_compare", "variable": "score", "op": ">=", "value": 5}
                }
            ]
        });
        assert!(validate_behavior_tree(&root).is_ok());

        let mut scene = Scene::default();
        scene
            .entities
            .insert("bot".into(), cube([0.5, 0.5, 1.6], [0.0, 0.0, 0.0]));
        scene.game.behavior_trees.insert(
            "bt".into(),
            BehaviorTreeDoc {
                entity: Some("bot".into()),
                root,
            },
        );
        scene.game.components.insert(
            "bot".into(),
            EntityGameComponents {
                behavior_tree: Some("bt".into()),
                ..EntityGameComponents::default()
            },
        );
        let rt = Runtime::from_scene(&scene, 60, 1, 10).unwrap();
        let mut ai = AiSystem::from_scene(&scene, None);
        let mut entities = rt.entities().clone();

        // With flag=false, inverter turns condition Failure into Success -> selector succeeds.
        let mut vars = BTreeMap::from([
            ("flag".into(), GameValue::Bool(false)),
            ("score".into(), GameValue::Int(10)),
        ]);
        ai.step_tick(
            AiTickInput {
                tick: 0,
                tick_rate: 60,
                scene: &scene,
                spatial: rt.spatial(),
                variables: &vars,
                noise_events: &[],
            },
            &mut entities,
        );
        assert_eq!(
            ai.query_state("bot", 1, 1).last_status,
            Some(BtStatus::Success)
        );

        // With flag=true, inverter fails -> repeat(count=2) runs twice: tick 1 Running, tick 2 Success.
        vars.insert("flag".into(), GameValue::Bool(true));
        ai.step_tick(
            AiTickInput {
                tick: 1,
                tick_rate: 60,
                scene: &scene,
                spatial: rt.spatial(),
                variables: &vars,
                noise_events: &[],
            },
            &mut entities,
        );
        assert_eq!(
            ai.query_state("bot", 2, 1).last_status,
            Some(BtStatus::Running)
        );
        ai.step_tick(
            AiTickInput {
                tick: 2,
                tick_rate: 60,
                scene: &scene,
                spatial: rt.spatial(),
                variables: &vars,
                noise_events: &[],
            },
            &mut entities,
        );
        assert_eq!(
            ai.query_state("bot", 3, 1).last_status,
            Some(BtStatus::Success)
        );
    }

    #[test]
    fn regression_eval_node_guards_against_excessive_depth() {
        let mut deep = json!({"type": "wait", "ticks": 0});
        for _ in 0..40 {
            deep = json!({"type": "inverter", "child": deep});
        }
        let mut scene = Scene::default();
        scene
            .entities
            .insert("bot".into(), cube([0.5, 0.5, 1.6], [0.0, 0.0, 0.0]));
        scene.game.behavior_trees.insert(
            "deep_bt".into(),
            BehaviorTreeDoc {
                entity: Some("bot".into()),
                root: deep,
            },
        );
        scene.game.components.insert(
            "bot".into(),
            EntityGameComponents {
                behavior_tree: Some("deep_bt".into()),
                ..EntityGameComponents::default()
            },
        );
        let rt = Runtime::from_scene(&scene, 60, 1, 10).unwrap();
        let mut ai = AiSystem::from_scene(&scene, None);
        let mut entities = rt.entities().clone();
        let vars = BTreeMap::new();
        ai.step_tick(
            AiTickInput {
                tick: 0,
                tick_rate: 60,
                scene: &scene,
                spatial: rt.spatial(),
                variables: &vars,
                noise_events: &[],
            },
            &mut entities,
        );
        assert_eq!(
            ai.query_state("bot", 1, 1).last_status,
            Some(BtStatus::Failure)
        );
    }
}
