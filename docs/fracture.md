# Fracture and Destruction

Formora splits closed manifold meshes into convex Voronoi pieces connected by breakable links.
When accumulated impulse from scripted impulses (`fracture.apply`) or rigid-body contacts exceeds a link's strength, the link breaks, disconnected components become independent dynamic rigid bodies, and break events feed directly into particle systems.
This page is the design of [#171](https://github.com/chrischeng-c4/formora/issues/171).

## Units and axes

Metres, kilograms, seconds, newton-seconds (`N·s`). Right-handed, Z up. Positions and vectors are `[x, y, z]`.
Piece geometry and simulation use `f64` and `libm` transcendental math (`atan2`, `sqrt`, `cos`, `sin`) with deterministic `BTreeMap`/`BTreeSet` ordering and explicit seeds.

## Voronoi fracture

`fracture.create` reads the source mesh asset of `entity` (leaving both the original entity and its mesh asset unmodified), validates that it is closed and manifold, generates `pieces` unique deterministic seed points inside the mesh, and clips the polyhedron against exact bisector half-planes with watertight shared intersection vertices and oriented cap polygons.

- `pieces`: integer in `2..=5000`. Values `> 5000` fail with `fracture.too_many_pieces`; values `< 2` fail with `input.invalid`.
- `distribution`: `"uniform"` (default) or `"radial"`. `"radial"` requires `center: [x, y, z]`.
- `seed`: required `u64` controlling seed point placement. Same seed yields an identical `data_hash`; a different seed yields a different `data_hash`.
- `inner_material`: optional material ID recorded for interior cut faces (validated against `scene.materials`).
- Conservation: for any closed convex mesh (e.g. a `4 × 0.2 × 3 m` wall with volume `2.4 m³`), the sum of all piece volumes equals the source mesh volume within relative error `< 1e-6`, and every piece is closed manifold with Euler characteristic `V - E + F == 2`.
- Storage: piece geometry and symmetric neighbor links are saved once in a content-addressed `FFRC` binary asset under `assets/<sha256>`. The scene document stores only the compact `FractureSet` descriptor in `Scene::fractures`.

## Damage, anchors, and impulses

`fracture.damage_set` configures link strength, anchored pieces, and an optional break event channel:

- `strength`: finite `f64 >= 0` in `N·s`.
- `anchors`:
  - `"bottom"` — anchors pieces whose bottom vertices sit along the lowest Z band of the fractured mesh.
  - `"top"` — anchors pieces whose top vertices sit along the highest Z band.
  - `"none"` — no anchored pieces.
  - `[u32, ...]` — explicit piece indices.
  - `{"min": [x, y, z], "max": [x, y, z]}` — anchors pieces whose centroid lies inside the world-space AABB.
- `emit_events`: optional event channel name (e.g. `"wall_break"`). When a link breaks, an event containing `frame`, `channel`, world-space `position`, accumulated `impulse`, and shared face `area` is recorded in the simulation `events` channel and forwarded to particle emitters subscribed to that channel (via `events: [{"type":"external","channel":...}]` or `spawn.on_event`).

`fracture.apply` schedules an impulse at a specific frame (1-indexed):

- `frame`: `>= 1`.
- `point`: world-space origin `[x, y, z]` in metres.
- `radius`: finite `f64 > 0` in metres. Links receive linear falloff `impulse * max(0, 1 - distance / radius)`.
- `impulse`: finite `f64 >= 0` in `N·s`.
- `direction`: optional direction vector (defaults to outward from `point`).

Rigid-body contact impulses from `0.5-01` bodies and colliders (e.g. projectiles hitting the wall or falling rubble) also accumulate against intact links.

## Cluster dynamics and caching

During `sim.bake`:

1. Intact connected components of pieces behave as single rigid clusters. Any component containing at least one anchored piece remains static (zero displacement).
2. When accumulated impulse on a link exceeds `strength`, the link breaks, excess impulse redistributes to adjacent intact links, and newly disconnected unanchored components become independent dynamic rigid bodies simulated by `rapier3d-f64` under gravity and scene colliders.
3. Per-piece poses are written to the `rigid_bodies` channel as `<entity>__p<index>`. The combined transformed geometry of all pieces is written to the `variable_mesh` channel under `<entity>` so `render.image --cache <id> --frame <n>` and `sim.export` work directly with no special renderer changes.
4. Break events are written to the `events` channel (with JSON detail containing `frame`, `channel`, `position`, `impulse`, `area`) and fed into matching particle emitters starting on the exact break frame.
5. Simulation checkpoints include full fracture state and accumulated break events so resuming `sim.bake` produces bit-identical output.

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `fracture.create` | edit | Split a closed manifold entity mesh into convex Voronoi pieces and links. |
| `fracture.damage_set` | edit | Set link break strength (`N·s`), anchor policy, and break event channel name. |
| `fracture.apply` | edit | Schedule an impulse with linear radial falloff at a given frame. |
| `fracture.inspect` | query | Return piece count, volumes, hash, and (with `frame`/`cache`) broken links, active clusters, and displacements. |

```sh
formora fracture create --project wall.formora --entity wall --pieces 50 --seed 11
formora ops run fracture.damage_set --project wall.formora --input '{"entity":"wall","strength":500,"anchors":"bottom","emit_events":"wall_break"}'
formora ops run fracture.apply --project wall.formora --input '{"entity":"wall","frame":10,"point":[0,0,1.5],"radius":0.6,"impulse":2000}'
formora sim bake --project wall.formora --start 1 --end 120 --seed 11 --cache main
formora fracture inspect --project wall.formora --entity wall --frame 120
```

## Limits

| Limit | Value |
|---|---|
| Min pieces | `2` |
| Max pieces | `5000` |
| Default density | `1000.0` kg/m³ |
| Default strength | `500.0` N·s |

## Errors

| Code | When |
|---|---|
| `fracture.non_manifold` | The entity's mesh is open, non-manifold, inconsistently wound, degenerate, or has non-positive volume. |
| `fracture.too_many_pieces` | Requested `pieces` exceeds `5000`. |
| `fracture.not_found` | The entity has no fracture setup. |

## Not there

Dynamic runtime re-fracturing of already-broken pieces, plastic metal bending, multi-level hierarchical clustering, and wood-grain/brick-mortar material-aware slicing.
