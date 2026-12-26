//! The five `nav.*`, `ai.*`, and `play.ai_state` operations registered once (#178).
//! See `docs/nav-ai.md`.
use crate::ai::{AiStateResult, validate_behavior_tree};
use crate::events::EventFsmScriptSystem;
use crate::navmesh::{
    NavBuildParams, NavMeshData, NavPathResult, build_navmesh, find_path, load_navmesh,
    meta_from_navmesh, static_geometry_sha256,
};
use crate::operations::load_script_assets;
use crate::replay::load_input_log;
use crate::runtime::Runtime;
use crate::spatial::validate_input_events;
use formora_core::error::{Code, Error, quoted};
use formora_core::game::{
    BehaviorTreeDoc, DEFAULT_NAV_AGENT_HEIGHT, DEFAULT_NAV_AGENT_RADIUS, DEFAULT_NAV_CELL_SIZE,
    DEFAULT_NAV_MAX_SLOPE_DEGREES, DEFAULT_NAV_MAX_STEP, DEFAULT_PERCEPTION_MEMORY_TICKS,
    DEFAULT_TICK_RATE, MAX_BEHAVIOR_TREES, MAX_PERCEPTION_MEMORY_TICKS, MAX_PERCEPTION_RANGE,
    PerceptionComponent,
};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::project::AssetId;
use formora_core::scene::{Scene, check_new_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

fn default_agent_radius() -> f64 {
    DEFAULT_NAV_AGENT_RADIUS
}
fn default_agent_height() -> f64 {
    DEFAULT_NAV_AGENT_HEIGHT
}
fn default_max_slope_degrees() -> f64 {
    DEFAULT_NAV_MAX_SLOPE_DEGREES
}
fn default_max_step() -> f64 {
    DEFAULT_NAV_MAX_STEP
}
fn default_cell_size() -> f64 {
    DEFAULT_NAV_CELL_SIZE
}
fn default_memory_ticks() -> u64 {
    DEFAULT_PERCEPTION_MEMORY_TICKS
}
fn default_tick_rate() -> u32 {
    DEFAULT_TICK_RATE
}

/// Registers `nav.build`, `nav.path`, `ai.set_tree`, `ai.set_perception`, and `play.ai_state`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let floor = || {
        (
            "scene.create",
            json!({"id": "floor", "kind": "cube", "size": [10.0, 10.0, 0.2], "translation": [4.0, 0.0, -0.1]}),
        )
    };
    let guard = || ("scene.create", json!({"id": "guard", "kind": "cube"}));
    for operation in [
        Operation::edit(
            "nav.build",
            "Build a deterministic navigation mesh from static scene geometry and store it as an asset",
            nav_build,
        )
        .example_after([floor()], json!({})),
        Operation::query(
            "nav.path",
            "Query a string-pulled A* path and total length between two points on the navigation mesh",
            nav_path,
        )
        .example_after(
            [floor(), ("nav.build", json!({}))],
            json!({"from": [0.0, 0.0, 0.0], "to": [8.0, 0.0, 0.0]}),
        ),
        Operation::edit(
            "ai.set_tree",
            "Author or replace a JSON behavior tree document and optionally bind it to an entity",
            ai_set_tree,
        )
        .example_after(
            [guard()],
            json!({
                "id": "guard_bt",
                "entity": "guard",
                "root": {"type": "wait", "ticks": 10}
            }),
        ),
        Operation::edit(
            "ai.set_perception",
            "Configure sight range, sight angle, hearing range, and memory ticks for an entity",
            ai_set_perception,
        )
        .example_after(
            [guard()],
            json!({
                "entity": "guard",
                "sight_range": 10.0,
                "sight_angle_degrees": 90.0,
                "hearing_range": 6.0
            }),
        ),
        Operation::query(
            "play.ai_state",
            "Inspect an entity's active behavior tree node path, blackboard, and perceived targets at a tick",
            play_ai_state,
        )
        .example_after(
            [
                guard(),
                (
                    "ai.set_perception",
                    json!({
                        "entity": "guard",
                        "sight_range": 10.0,
                        "sight_angle_degrees": 90.0,
                        "hearing_range": 6.0
                    }),
                ),
            ],
            json!({"entity": "guard", "at_tick": 0, "seed": 7}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

/// Loads the optional built navmesh asset bytes from a project asset loader.
pub fn load_navmesh_asset(
    scene: &Scene,
    load: impl Fn(&AssetId) -> Result<std::sync::Arc<[u8]>>,
) -> Result<Option<NavMeshData>> {
    let Some(meta) = &scene.game.navmesh else {
        return Ok(None);
    };
    let asset_id: AssetId = meta.asset.parse()?;
    let bytes = load(&asset_id)?;
    let data = load_navmesh(&bytes)?;
    Ok(Some(data))
}

// ---- nav.build ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NavBuildInput {
    /// Agent radius in metres used for boundary erosion (> 0, <= 100). Default 0.3.
    #[serde(default = "default_agent_radius")]
    agent_radius: f64,
    /// Agent overhead clearance height in metres (> 0, <= 100). Default 1.8.
    #[serde(default = "default_agent_height")]
    agent_height: f64,
    /// Maximum walkable slope angle in degrees (0..=89.9). Default 45.0.
    #[serde(default = "default_max_slope_degrees")]
    max_slope_degrees: f64,
    /// Maximum walkable step height between adjacent cells in metres (>= 0, <= 100). Default 0.3.
    #[serde(default = "default_max_step")]
    max_step: f64,
    /// Horizontal heightfield grid cell size in metres (> 0, <= 100). Default 0.1.
    #[serde(default = "default_cell_size")]
    cell_size: f64,
}

#[derive(Serialize, JsonSchema)]
struct NavBuildOutput {
    asset: String,
    geometry_sha256: String,
    polygon_count: usize,
    vertex_count: usize,
    cell_count: u64,
}

fn nav_build(cx: &mut EditContext, input: NavBuildInput) -> Result<NavBuildOutput> {
    let params = NavBuildParams {
        agent_radius: input.agent_radius,
        agent_height: input.agent_height,
        max_slope_degrees: input.max_slope_degrees,
        max_step: input.max_step,
        cell_size: input.cell_size,
    };
    let (data, bytes) = build_navmesh(cx.scene(), params)?;
    let asset_id = cx.add_asset(bytes)?;
    let asset = asset_id.to_string();
    let meta = meta_from_navmesh(asset.clone(), &data);
    let out = NavBuildOutput {
        asset,
        geometry_sha256: meta.geometry_sha256.clone(),
        polygon_count: meta.polygon_count,
        vertex_count: meta.vertex_count,
        cell_count: meta.cell_count,
    };
    cx.scene_mut().game.navmesh = Some(meta);
    Ok(out)
}

// ---- nav.path ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NavPathInput {
    /// Start point `[x, y, z]` in metres.
    from: [f64; 3],
    /// Goal point `[x, y, z]` in metres.
    to: [f64; 3],
}

#[derive(Serialize, JsonSchema)]
struct NavPathOutput {
    waypoints: Vec<[f64; 3]>,
    length: f64,
    polygon_path: Vec<usize>,
    asset: String,
}

fn nav_path(cx: &mut QueryContext, input: NavPathInput) -> Result<NavPathOutput> {
    let scene = cx.scene()?;
    let Some(meta) = &scene.game.navmesh else {
        return Err(Error::new(
            Code::NavNotBuilt,
            "",
            "no navigation mesh has been built for this project",
        )
        .hint("run nav.build before querying nav.path"));
    };
    let current_hash = static_geometry_sha256(scene)?;
    if current_hash != meta.geometry_sha256 {
        return Err(Error::new(
            Code::NavStale,
            "",
            "static scene geometry changed after the navigation mesh was built",
        )
        .hint("run nav.build again to rebuild the navigation mesh"));
    }
    let asset_id: AssetId = meta.asset.parse()?;
    let bytes = cx.asset(&asset_id)?;
    let data = load_navmesh(&bytes)?;
    let NavPathResult {
        waypoints,
        length,
        polygon_path,
    } = find_path(&data, input.from, input.to)?;
    Ok(NavPathOutput {
        waypoints,
        length,
        polygon_path,
        asset: meta.asset.clone(),
    })
}

// ---- ai.set_tree ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AiSetTreeInput {
    /// Behavior tree ID.
    id: String,
    /// Optional entity ID to bind this behavior tree to.
    entity: Option<String>,
    /// Root JSON behavior tree node.
    root: Value,
}

#[derive(Serialize, JsonSchema)]
struct AiSetTreeOutput {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    entity: Option<String>,
    node_count: usize,
    max_depth: usize,
}

fn ai_set_tree(cx: &mut EditContext, input: AiSetTreeInput) -> Result<AiSetTreeOutput> {
    check_new_id("/id", &input.id)?;
    if let Some(eid) = &input.entity {
        if !cx.scene().entities.contains_key(eid) {
            return Err(Error::new(
                Code::EntityNotFound,
                "/entity",
                format!("entity {} does not exist", quoted(eid)),
            ));
        }
    }
    if !cx.scene().game.behavior_trees.contains_key(&input.id)
        && cx.scene().game.behavior_trees.len() >= MAX_BEHAVIOR_TREES
    {
        return Err(Error::new(
            Code::LimitExceeded,
            "/id",
            format!("at most {MAX_BEHAVIOR_TREES} behavior trees allowed"),
        ));
    }
    let (node_count, max_depth) = validate_behavior_tree(&input.root)?;
    let doc = BehaviorTreeDoc {
        entity: input.entity.clone(),
        root: input.root,
    };
    cx.scene_mut()
        .game
        .behavior_trees
        .insert(input.id.clone(), doc);
    if let Some(eid) = &input.entity {
        cx.scene_mut()
            .game
            .components
            .entry(eid.clone())
            .or_default()
            .behavior_tree = Some(input.id.clone());
    }
    Ok(AiSetTreeOutput {
        id: input.id,
        entity: input.entity,
        node_count,
        max_depth,
    })
}

// ---- ai.set_perception ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AiSetPerceptionInput {
    /// Entity ID to configure perception on.
    entity: String,
    /// Sight range in metres (>= 0, <= 10,000).
    sight_range: f64,
    /// Full sight cone angle in degrees (0..=360).
    sight_angle_degrees: f64,
    /// Hearing range in metres (>= 0, <= 10,000) for `noise` events.
    hearing_range: f64,
    /// Memory retention duration in ticks (default 300).
    #[serde(default = "default_memory_ticks")]
    memory_ticks: u64,
    /// Remove the perception component when true.
    #[serde(default)]
    remove: bool,
}

#[derive(Serialize, JsonSchema)]
struct AiSetPerceptionOutput {
    entity: String,
    removed: bool,
}

fn ai_set_perception(
    cx: &mut EditContext,
    input: AiSetPerceptionInput,
) -> Result<AiSetPerceptionOutput> {
    if !cx.scene().entities.contains_key(&input.entity) {
        return Err(Error::new(
            Code::EntityNotFound,
            "/entity",
            format!("entity {} does not exist", quoted(&input.entity)),
        ));
    }
    if input.remove {
        if let Some(comps) = cx.scene_mut().game.components.get_mut(&input.entity) {
            comps.perception = None;
        }
        let empty = cx
            .scene()
            .game
            .components
            .get(&input.entity)
            .is_some_and(|c| c.is_empty());
        if empty {
            cx.scene_mut().game.components.remove(&input.entity);
        }
        return Ok(AiSetPerceptionOutput {
            entity: input.entity,
            removed: true,
        });
    }
    if !input.sight_range.is_finite() || !(0.0..=MAX_PERCEPTION_RANGE).contains(&input.sight_range)
    {
        return Err(Error::new(
            Code::InputInvalid,
            "/sight_range",
            format!("sight_range must be finite in 0..={MAX_PERCEPTION_RANGE}"),
        ));
    }
    if !input.sight_angle_degrees.is_finite() || !(0.0..=360.0).contains(&input.sight_angle_degrees)
    {
        return Err(Error::new(
            Code::InputInvalid,
            "/sight_angle_degrees",
            "sight_angle_degrees must be finite in 0..=360",
        ));
    }
    if !input.hearing_range.is_finite()
        || !(0.0..=MAX_PERCEPTION_RANGE).contains(&input.hearing_range)
    {
        return Err(Error::new(
            Code::InputInvalid,
            "/hearing_range",
            format!("hearing_range must be finite in 0..={MAX_PERCEPTION_RANGE}"),
        ));
    }
    if input.memory_ticks > MAX_PERCEPTION_MEMORY_TICKS {
        return Err(Error::new(
            Code::InputInvalid,
            "/memory_ticks",
            format!("memory_ticks must be in 0..={MAX_PERCEPTION_MEMORY_TICKS}"),
        ));
    }
    let comp = PerceptionComponent {
        sight_range: input.sight_range,
        sight_angle_degrees: input.sight_angle_degrees,
        hearing_range: input.hearing_range,
        memory_ticks: input.memory_ticks,
    };
    cx.scene_mut()
        .game
        .components
        .entry(input.entity.clone())
        .or_default()
        .perception = Some(comp);
    Ok(AiSetPerceptionOutput {
        entity: input.entity,
        removed: false,
    })
}

// ---- play.ai_state ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PlayAiStateInput {
    /// Entity ID whose AI state to inspect.
    entity: String,
    /// Completed tick index to inspect (0..=1,000,000).
    #[serde(default)]
    at_tick: u64,
    /// Fixed tick rate in Hz (1..=240). Defaults to 60.
    #[serde(default = "default_tick_rate")]
    tick_rate: u32,
    /// Explicit PRNG seed. Defaults to 0.
    #[serde(default)]
    seed: u64,
    /// Optional path to a JSON input log file.
    input_log: Option<String>,
}

fn play_ai_state(cx: &mut QueryContext, input: PlayAiStateInput) -> Result<AiStateResult> {
    let scene = cx.scene()?;
    if !scene.entities.contains_key(&input.entity) {
        return Err(Error::new(
            Code::EntityNotFound,
            "/entity",
            format!("entity {} does not exist", quoted(&input.entity)),
        ));
    }
    let mut runtime = Runtime::from_scene(scene, input.tick_rate, input.seed, input.at_tick)?;
    let navmesh = load_navmesh_asset(scene, |id| cx.asset(id))?;
    runtime.attach_ai(scene, navmesh);
    let events = match &input.input_log {
        Some(path) => load_input_log(Path::new(path))?,
        None => Vec::new(),
    };
    validate_input_events(runtime.input_map(), &events, "/input_log")?;
    let script_assets = load_script_assets(scene, |id| cx.asset(id))?;
    let mut sys = EventFsmScriptSystem::from_scene(scene, &script_assets)?;
    if input.at_tick > 0 {
        let _ = sys.run_ticks(&mut runtime, input.at_tick, &events)?;
    } else {
        runtime.evaluate_initial_ai_perception();
    }
    Ok(runtime
        .ai()
        .map(|ai| ai.query_state(&input.entity, runtime.completed_ticks(), input.seed))
        .unwrap_or_else(|| AiStateResult {
            entity: input.entity,
            at_tick: runtime.completed_ticks(),
            seed: input.seed,
            active_node_path: None,
            last_status: None,
            blackboard: Default::default(),
            perceived: Vec::new(),
        }))
}
