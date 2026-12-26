# Navigation mesh, behavior trees, and AI perception

Formora provides deterministic, clean-room navigation mesh generation (`nav.build`),
pathfinding with A* and funnel string-pulling (`nav.path`), JSON behavior trees
(`ai.set_tree`), entity sight and hearing perception (`ai.set_perception`), and
per-tick AI state inspection (`play.ai_state`).

All algorithms are implemented in `crates/formora-game` with zero external navmesh
dependencies, `libm` trigonometry, sorted `BTreeMap`/`BTreeSet` iteration, and zero
`unsafe` code.

## Conventions and limits

- **Units**: metres (positions, distances, radii, heights, step heights, cell sizes), degrees (`max_slope_degrees`, `sight_angle_degrees`), ticks (`memory_ticks`, `wait.ticks`), right-handed Z-up axes.
- **Determinism**: identical static geometry, parameters, seed, and inputs produce byte-identical navmesh asset SHA-256 digests and identical runtime AI state hashes. A* tie-breaking uses ascending polygon index.
- **Static geometry for `nav.build`**: mesh entities that are **not** referenced by `scene.doors`, do not have `character`, `velocity`, `trigger`, `perception`, or `behavior_tree` components, and are not cameras or reserved dynamic actor IDs (`robot`, `guard`, `target`).
- **Staleness**: `nav.build` stores a SHA-256 digest of the canonical static geometry. Adding, removing, or modifying static geometry causes subsequent `nav.path` calls to fail with `nav.stale` until `nav.build` is run again.

| Parameter | Default | Limit | Error |
|---|---|---|---|
| `agent_radius` | `0.3` m | `> 0..=100` m | `input.invalid` |
| `agent_height` | `1.8` m | `> 0..=100` m | `input.invalid` |
| `max_slope_degrees` | `45.0` deg | `0..=89.9` deg | `input.invalid` |
| `max_step` | `0.3` m | `>= 0..=100` m | `input.invalid` |
| `cell_size` | `0.1` m | `> 0..=100` m | `input.invalid` |
| Heightfield grid cells (`nx * ny`) | - | `<= 4,000,000` | `nav.grid_too_large` |
| Behavior tree depth | - | `<= 32` | `ai.tree_too_deep` |
| Behavior tree total nodes | - | `<= 1,000` | `limit.exceeded` |
| Behavior trees per project | - | `<= 256` | `limit.exceeded` |
| `sight_range` / `hearing_range` | required | `>= 0..=10,000` m | `input.invalid` |
| `sight_angle_degrees` | required | `0..=360` deg | `input.invalid` |
| `memory_ticks` | `300` | `0..=1,000,000` | `input.invalid` |

## Operations

| Operation | Effect | CLI alias | Purpose |
|---|---|---|---|
| `nav.build` | `edit` | `formora nav build` | Build a deterministic navmesh from static scene geometry and store it as a content-addressed asset |
| `nav.path` | `query` | `formora nav path` | Compute a string-pulled A* path and total length between two world points |
| `ai.set_tree` | `edit` | `formora ai set-tree` | Author or replace a JSON behavior tree document and optionally bind it to an entity |
| `ai.set_perception` | `edit` | `formora ai set-perception` | Configure sight range, sight cone angle, hearing range, and memory ticks for an entity |
| `play.ai_state` | `query` | `formora play ai-state` | Inspect an entity's active behavior tree node path, blackboard, and perceived targets at a tick |

Examples:

```sh
formora nav build --project course.formora --agent-radius 0.3 --agent-height 1.8 --max-slope-degrees 45 --max-step 0.3 --cell-size 0.1
formora nav path --project course.formora --from 0,0,0 --to 8,0,0
formora ai set-tree --project course.formora --input guard_bt.json
formora ai set-perception --project course.formora --entity guard --sight-range 10 --sight-angle-degrees 90 --hearing-range 6
formora play ai-state --project course.formora --entity guard --at-tick 120 --seed 7
```

## Navigation mesh (`nav.build` and `nav.path`)

1. Collect world-space triangles from all static mesh entities.
2. Compute the XY bounding box and check `nx * ny <= 4,000,000` **before** allocating grid cells (`nav.grid_too_large` if exceeded).
3. Rasterize triangles into a vertical heightfield:
   - Upward faces (`normal.z > 0`) are walkable when `normal.z >= cos(max_slope_degrees)`.
   - Downward faces (`normal.z < 0`) mark ceilings; spans with overhead clearance `< agent_height` are non-walkable.
   - Closed solid volumes block spans beneath their top face.
   - Near-vertical wall faces block cells along their 2D segment over `[z_min, z_max]`.
4. Link adjacent spans where `|z_a - z_b| <= max_step`.
5. Compute Euclidean distance to the nearest non-walkable boundary or drop-off and erode spans closer than `agent_radius`.
6. Greedily merge surviving spans into convex polygons in deterministic `(y, x, z)` order and compute shared portal edges (including partial T-junction overlaps).
7. Store canonical sorted JSON in `assets/<sha256>` and record metadata plus `geometry_sha256` in `game.navmesh`.
8. `nav.path` validates the navmesh exists (`nav.not_built`), matches current static geometry (`nav.stale`), locates start and goal polygons (`nav.point_off_mesh`), runs deterministic A* (`nav.no_path` if disconnected), and applies funnel string-pulling.

## Behavior trees (`ai.set_tree`)

Supported node types:

| Type | Fields | Semantics |
|---|---|---|
| `sequence` | `children: [Node]` | Runs children left-to-right; fails on first failure, succeeds when all succeed. |
| `selector` | `children: [Node]` | Runs children left-to-right; succeeds on first success, fails when all fail. |
| `inverter` | `child: Node` | Flips `success <-> failure`; passes `running` through. |
| `repeat` | `child: Node`, `count?: u64` | Repeats `child` up to `count` times (or indefinitely when omitted). Runs at most one iteration per tick. |
| `wait` | `ticks?: u64` (default `1`) | Returns `running` for `ticks` ticks, then `success`. |
| `move_to` | `target?: [x,y,z]`, `entity?: id`, `target_from_perception?: bool`, `stop_distance?: f64` (default `0.5`), `speed?: f64`, `respect_player_input?: bool` | Moves toward the target using the built navmesh (or direct planar movement if no navmesh is built yet) with simple disc separation between characters. |
| `emit_event` | `event: string`, `entity?: id`, `payload?: Value` (<= 4 KiB) | Emits a game event into the FIFO queue and returns `success`. |
| `condition` | `check`: `has_perceived_target` / `distance_within` / `variable_equals` / `variable_compare` / `blackboard_exists` | Evaluates predicate and returns `success` or `failure`. |

Depth is counted with root = 1; depth > 32 fails with `ai.tree_too_deep`. Unknown node `type` fails with `ai.unknown_node`.

## Perception (`ai.set_perception`)

Each entity with a perception component runs every tick (and at tick 0 for `play.ai_state` inspection):

- **Sight**: detects other non-static entities within `sight_range`, within half-angle `sight_angle_degrees / 2` of the observer's forward `+X` direction (rotated by entity yaw), and unobstructed according to `Occluders` line-of-sight (closed doors and static walls block sight).
- **Hearing**: detects `noise` events emitted within `hearing_range`.
- **Memory**: keeps perceived entries in memory for `memory_ticks` (default `300`) after losing direct sight or hearing.

## `robot_course` template integration

`build_robot_course()` attaches a default behavior tree (`robot_bt`) to `robot` that emits `door.open` on `door`, waits for the door to open, and moves to the goal `[7.5, 0.0, 0.0]` with `respect_player_input: true`. Running `formora play run --ticks 3600 --seed 7` without an input log completes autonomously with `result.variables.won == true`.

## Errors

| Code | Exit | Meaning |
|---|---|---|
| `nav.not_built` | 1 | No navigation mesh has been built for this project. |
| `nav.stale` | 1 | Static scene geometry changed after the navigation mesh was built. |
| `nav.point_off_mesh` | 1 | A requested start or goal point is not on the navigation mesh. |
| `nav.no_path` | 1 | No walkable navigation path exists between the requested points. |
| `nav.grid_too_large` | 1 | Heightfield grid cell count exceeds `4,000,000`. |
| `ai.unknown_node` | 1 | A behavior tree contains an unknown node type. |
| `ai.tree_too_deep` | 1 | A behavior tree exceeds the maximum depth of `32`. |
