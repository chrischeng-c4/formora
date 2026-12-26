# Cloth Simulation

`formora-physics` simulates thin-shell cloth using a clean-room Extended Position-Based Dynamics (XPBD) solver implemented directly from published papers (Müller et al., 2007; Macklin et al., 2016).
External agents configure cloth properties on mesh entities with `cloth.set`, bake fixed-topology `vertex_positions` simulation cache channels with `sim.bake`, and measure simulation quality with `cloth.inspect`.
This page is the design of [#168](https://github.com/chrischeng-c4/formora/issues/168).

## Units and axes

Metres, kilograms, seconds, newtons. Right-handed, Z up. Positions and vectors are `[x, y, z]`.
Area density is in `kg/m²`. Stretch, shear, bending, and pressure compliance are in `m/N`.
Thickness is in metres (default `0.005` m). Pressure is a dimensionless target volume multiplier applied to closed meshes (e.g. `1.2` for 120% of rest volume).
All simulation math uses `f64` with `libm` transcendental functions (`sqrt`, `acos`, `sin`, `cos`) for cross-platform determinism.

## Presets

| Preset | `area_density` (`kg/m²`) | `stretch_compliance` (`m/N`) | `shear_compliance` (`m/N`) | `bending_compliance` (`m/N`) | `damping` |
|---|---:|---:|---:|---:|---:|
| `cotton` | `0.20` | `1e-5` | `2e-5` | `5e-3` | `0.02` |
| `silk` | `0.08` | `2e-5` | `5e-5` | `2e-2` | `0.01` |
| `leather` | `0.80` | `5e-6` | `1e-5` | `5e-4` | `0.04` |
| `rubber` | `0.90` | `2e-3` | `4e-3` | `1e-3` | `0.03` |

Every preset value can be overridden individually in `cloth.set`.

## Scene data

Authored cloth components are stored in `Scene::cloth: BTreeMap<String, ClothConfig>`, keyed by entity ID.
Empty maps are omitted when saving, so existing `project.json` files without cloth stay byte-identical.

- Deleting an entity removes its cloth entry.
- Renaming an entity moves its cloth entry atomically.
- `physics_input_hash` in `sim_cache.rs` includes every cloth configuration, its world transform, and its mesh asset SHA-256 hash so changing cloth parameters, pins, or geometry marks existing caches stale.

| Field | Default | Range | Meaning |
|---|---|---|---|
| `preset` | `"cotton"` | `cotton`, `silk`, `leather`, `rubber` | Base material preset |
| `area_density` | from preset | `1e-6..=1e6` | Surface mass density (`kg/m²`) |
| `stretch_compliance` | from preset | `0.0..=1e6` | Edge stretch XPBD compliance (`m/N`) |
| `shear_compliance` | from preset | `0.0..=1e6` | Opposite-diagonal shear XPBD compliance (`m/N`) |
| `bending_compliance` | from preset | `0.0..=1e6` | Dihedral bending XPBD compliance (`m/N`) |
| `damping` | from preset | `0.0..=1.0` | Linear velocity damping per substep |
| `pins` | `null` | `{ vertex_group: string }` | Pins all vertices with weight `> 0` in the named mesh vertex group |
| `self_collision` | `false` | boolean | Enables spatial-hashed non-adjacent vertex-to-triangle self-collision |
| `thickness` | `0.005` | `1e-5..=1.0` | Shell thickness in metres |
| `pressure` | `null` | `0.0..=10.0` | Optional target volume multiplier for closed meshes (`> 0` enables constraint) |
| `pressure_compliance` | `0.0` when `pressure` set | `0.0..=1e6` | Volume constraint XPBD compliance |
| `substeps` | `10` | `1..=64` | XPBD substeps per frame |

## Solver behavior

1. **Constraints**:
   - **Stretch**: unique undirected edges `(a, b)` with rest length `L0`.
   - **Shear**: opposite-vertex pairs `(c, d)` across interior shared edges `(a, b)`.
   - **Bending**: dihedral angle between adjacent triangles sharing interior edge `(a, b)`, preserving initial rest angle `θ0`.
   - **Pins**: pinned vertices (`weight > 0`) have zero inverse mass and remain locked at their initial world positions (displacement `< 1e-12` m).
   - **Pressure**: closed-mesh signed volume constraint `V = pressure * V0` solved with exact vertex gradients after stretch, shear, and bending.
2. **Determinism & graph coloring**:
   - Constraints are sorted canonically by vertex indices and greedily graph-colored so no two constraints in the same color share a vertex.
   - Multi-threaded execution (`threads >= 2`) evaluates disjoint constraints within each color in parallel and writes deltas to disjoint vertices using zero `unsafe`.
   - Results and cache SHA-256 hashes are bit-identical regardless of thread count (`1` vs `8`).
3. **Wind and force fields**:
   - Reads `Scene::physics_fields` in sorted ID order (`uniform`, `point`, `vortex`, `turbulence`, `drag`).
   - Uniform fields apply aerodynamic normal drag and tangential shear across triangle areas; turbulence uses the explicit simulation seed and `libm` trigonometric functions.
4. **Collision**:
   - Collides cloth vertices against enabled non-sensor `0.5-01` rigid-body colliders (`sphere`, `box`, `capsule`, `cylinder`, `convex_hull`, `trimesh`) with shell offset `thickness` and Coulomb tangential friction.
   - Optional self-collision builds a deterministic `BTreeMap` spatial hash of triangles each substep, detects non-adjacent vertex-to-triangle contacts (vertices not in the triangle whose rest distance is `>= thickness`), and separates them to at least `thickness` so minimum runtime separation stays `>= 0.5 * thickness`.
5. **Non-destructive output & exact resume**:
   - `sim.bake` writes fixed-topology `vertex_positions` (`FSMC` kind `2`) frames without modifying the source mesh asset.
   - Combined rigid-body + cloth bakes store a versioned SHA-256-verified `FCPK` checkpoint containing exact IEEE-754 `f64` vertex positions, velocities, and simulation time for bit-identical resume.

## Operations

| Operation | Effect | Purpose |
|---|---|---|
| `cloth.set` | edit | Attach, update, or remove a cloth simulation component on a mesh entity. |
| `cloth.inspect` | query | Measure `max_stretch_ratio`, `penetrations`, `self_intersections`, `min_self_distance`, `min_collider_distance`, `max_pin_displacement`, `kinetic_energy`, and `volume` for a baked frame. |
| `sim.bake` | edit | Extended with optional `ids` and `threads` (`1..=64`, default `1`) to bake cloth `vertex_positions` channels deterministically. |

```sh
formora ops run cloth.set --project wall.formora --input '{"entity":"flag","preset":"cotton","pins":{"vertex_group":"pole"},"self_collision":true,"thickness":0.005}'
formora sim bake --project wall.formora --ids flag --start 1 --end 120 --seed 1 --threads 8
formora cloth inspect --project wall.formora --entity flag --frame 120
```

## Limits

| Limit | Value |
|---|---|
| Vertices per cloth mesh | `100,000` |
| Substeps per frame | `1..=64` (default `10`) |
| Solver threads | `1..=64` (default `1`) |
| Thickness | `1e-5..=1.0` m (default `0.005` m) |
| Pressure multiplier | `0.0..=10.0` |

## Errors

| Code | When |
|---|---|
| `cloth.group_not_found` | The named pin `vertex_group` does not exist on the entity's mesh. |
| `cloth.invalid_value` | The entity is missing or not a mesh, or a numeric cloth parameter is non-finite or out of range. |
| `cloth.limit_exceeded` | The cloth mesh has more than `100,000` vertices. |
| `cloth.not_found` | No cloth component exists on the requested entity. |

## Not there

Hair/fur, tearing, FEM muscles and fat, two-way cloth-to-rigid-body coupling, sculpting cloth brushes, and soft bodies (`#173`).
